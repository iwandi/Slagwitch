//! RON config types (spec 05). One typed top-level value per file:
//! `Engine(...)`, `Schema(...)`, `Patterns({...})`. Closed choices are enums, so a typo is a
//! parse error. Unknown fields are rejected.
use serde::Deserialize;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------------------------
// engine.ron
// ---------------------------------------------------------------------------------------------
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    /// Engine-content modules (P1: physics) merged into the project: directories, relative to
    /// the project, each with `schema/*.ron` and `patterns/*.ron` (and Slang jobs the host
    /// builds alongside the project's).
    #[serde(default)]
    pub modules: Vec<String>,
    /// Extra module search roots, relative to the project (spec 14 §3).
    #[serde(default)]
    pub module_paths: Vec<String>,
    /// Module options switched on: `"<module>.<option>"`.
    #[serde(default)]
    pub options: Vec<String>,
    /// The app shell (spec 14 §4): window, stepping, startup screens.
    #[serde(default)]
    pub app: AppCfg,
    #[serde(default)]
    pub fabric: FabricCfg,
    #[serde(default)]
    pub threads: ThreadsCfg,
    #[serde(default)]
    pub slang: SlangCfg,
    #[serde(default)]
    pub debug: DebugCfg,
}

/// `engine.ron` `app` (spec 14 §4).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct AppCfg {
    pub title: String,
    pub size: (u32, u32),
    /// Fixed simulation steps per second.
    pub fixed_hz: f64,
    /// At most this many steps per presented frame (a slow frame drops time beyond it).
    pub max_steps: u32,
    /// UI screens spawned at start.
    pub screens: Vec<String>,
    /// Frames an `--offscreen` run takes without `--frames`.
    pub offscreen_frames: u64,
    /// Minimum screen-space LOD size in pixels (0: always the finest level).
    pub lod_px: Option<f32>,
    /// Named variables (`--var name=value` overrides): `map` picks the active map.
    pub vars: BTreeMap<String, String>,
}

/// `input/*.ron` `players`: how local devices become players (spec 10 §3, spec 14 §6), applied
/// by the gameplay module's `player_slots` job.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct PlayersCfg {
    /// 1: one player driven by every device; more: devices join with Enter / Start.
    pub max: u32,
    pub keyboard_scheme: String,
    pub pad_scheme: String,
    /// Players the AI keeps while fewer humans play (1: an attract mode).
    pub ai_min: u32,
    /// One player: frames without input before the AI takes over (0: never).
    pub attract_after: u32,
}

impl Default for PlayersCfg {
    fn default() -> Self {
        PlayersCfg { max: 1, keyboard_scheme: "keyboard_mouse".into(), pad_scheme: "gamepad".into(), ai_min: 0, attract_after: 0 }
    }
}

impl Default for AppCfg {
    fn default() -> Self {
        AppCfg {
            title: "Slagwitch".into(),
            size: (1600, 900),
            fixed_hz: 60.0,
            max_steps: 4,
            screens: Vec::new(),
            offscreen_frames: 600,
            lod_px: None,
            vars: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct FabricCfg {
    pub arena_reserve: ByteSize,
    pub min_order: u8,
    pub max_order: u8,
    pub id_page_bits: u8,
    pub decommit: Decommit,
    pub large_pages: bool,
    pub repattern_budget_us: u32,
}

impl Default for FabricCfg {
    fn default() -> Self {
        FabricCfg {
            arena_reserve: ByteSize(16 << 30),
            min_order: 12,
            max_order: 22,
            id_page_bits: 8,
            decommit: Decommit::Lazy,
            large_pages: false,
            repattern_budget_us: 500,
        }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decommit {
    Lazy,
    Eager,
    Never,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct ThreadsCfg {
    pub reserve: u32,
    pub pin: bool,
}
impl Default for ThreadsCfg {
    fn default() -> Self {
        ThreadsCfg { reserve: 1, pin: true }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Jit,
    Aot,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct SlangCfg {
    pub dev_backend: Backend,
    pub ship_backend: Backend,
}
impl Default for SlangCfg {
    fn default() -> Self {
        SlangCfg { dev_backend: Backend::Jit, ship_backend: Backend::Aot }
    }
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct DebugCfg {
    pub sanitizer: bool,
    pub bounds_checks: bool,
    pub count_allocations: bool,
    pub nan_check: bool,
}
impl Default for DebugCfg {
    fn default() -> Self {
        DebugCfg { sanitizer: true, bounds_checks: true, count_allocations: true, nan_check: false }
    }
}

/// A byte size written as `"16GiB"`, `"512MiB"`, `"64KiB"`, `"4096"` or a plain integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteSize(pub u64);

impl<'de> Deserialize<'de> for ByteSize {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(u64),
            Str(String),
        }
        match Raw::deserialize(d)? {
            Raw::Num(n) => Ok(ByteSize(n)),
            Raw::Str(s) => parse_byte_size(&s).map(ByteSize).ok_or_else(|| serde::de::Error::custom(format!("invalid byte size {s:?}"))),
        }
    }
}

pub fn parse_byte_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().ok()?;
    let mul: u64 = match unit.trim() {
        "" | "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    };
    n.checked_mul(mul)
}

// ---------------------------------------------------------------------------------------------
// schema/*.ron
// ---------------------------------------------------------------------------------------------
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(default)]
    pub components: BTreeMap<String, ComponentCfg>,
    /// Typed command buffers (M4d; `events` is accepted as the earlier name).
    #[serde(default, alias = "events")]
    pub commands: BTreeMap<String, CommandCfg>,
    #[serde(default)]
    pub spatial: BTreeMap<String, SpatialCfg>,
    /// Asset types (A0, spec 09 §4.4): structs of read-only blobs the host uploads and jobs read
    /// through `Asset<T>`.
    #[serde(default)]
    pub assets: BTreeMap<String, AssetCfg>,
    /// Animation channels (A1, spec 09 §4.1): `"Component.field": (interp: Linear)`.
    #[serde(default)]
    pub animation: BTreeMap<String, ChannelCfg>,
    /// Relations (spec 10 §8.2): `"inventory": (child: "Item.owner", parent_list: "Inventory.items")`.
    #[serde(default)]
    pub relations: BTreeMap<String, crate::gameplay::RelationCfg>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct AssetCfg {
    pub fields: Vec<FieldCfg>,
}

/// An animated field (spec 09 §4.1).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct ChannelCfg {
    pub interp: Interp,
    /// Keys with a non-zero `event` record `AnimEvent` commands when sampling crosses them.
    #[serde(default)]
    pub events: bool,
    /// Phase of the generated track samplers (before every resolver phase).
    #[serde(default = "animate_phase")]
    pub phase: String,
}

fn animate_phase() -> String {
    "animate".into()
}

/// Channel interpolation (spec 09 §4.5).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interp {
    /// Numbers, vectors and matrices of F32.
    Linear,
    /// Quaternions (F32x4): slerp between keys, normalized blends.
    Rotation,
    /// The key at or before the time: any type.
    Step,
    /// Like Linear, on a Catmull-Rom curve through the keys (smooth at every key).
    Cubic,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct ComponentCfg {
    #[serde(default)]
    pub fields: Vec<FieldCfg>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub split: Split,
    #[serde(default)]
    pub gpu: Gpu,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Split {
    #[default]
    Component,
    Field,
}

/// GPU residency of a component (spec 07 §4.3).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Gpu {
    #[default]
    None,
    Mirror,
    Gpu,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct FieldCfg {
    pub name: String,
    pub ty: FieldType,
    #[serde(default)]
    pub default: Option<DefaultValue>,
    #[serde(default)]
    pub migrate: Option<Migrate>,
}

/// Field types (spec 05 §4). Vectors `<S>x<N>`, matrices `F32x3x3`/`F32x4x4`, fixed arrays.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum FieldType {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F16,
    F32,
    F64,
    Bool32,
    F32x2,
    F32x3,
    F32x4,
    F64x2,
    F64x3,
    F64x4,
    I32x2,
    I32x3,
    I32x4,
    U32x2,
    U32x3,
    U32x4,
    F32x3x3,
    F32x4x4,
    Array(Box<FieldType>, u32),
    InstanceRef,
}

/// A default value: a number, a bool, or a list of numbers (vectors, matrices, arrays).
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum DefaultValue {
    Bool(bool),
    Num(f64),
    List(Vec<f64>),
}

/// Reload migration rule for a field (spec 01 §8.3).
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Migrate {
    Cast,
    Default,
    Keep,
    Fn(String),
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct CommandCfg {
    #[serde(default)]
    pub fields: Vec<FieldCfg>,
    /// `InstanceRef` field naming the command's target: keyed commands reach the target's
    /// `Commands<E>` jobs (M4c).
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default = "one")]
    pub lifetime: u32,
}
fn one() -> u32 {
    1
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct SpatialCfg {
    pub dims: u8,
    pub bounds: Bounds,
    pub cell_size: f64,
    pub key: String,
    /// Reserved (M6c: the index design has no storage cells to split or merge); optional.
    #[serde(default)]
    pub split_at: u32,
    #[serde(default)]
    pub merge_threshold: f64,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub min: Point,
    pub max: Point,
}

/// `(x, y)` or `(x, y, z)`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(untagged)]
pub enum Point {
    P2((f64, f64)),
    P3((f64, f64, f64)),
}

// ---------------------------------------------------------------------------------------------
// patterns/*.ron
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, Default)]
pub struct Patterns(pub BTreeMap<String, PatternCfg>);

// Deserialized as a one-element tuple struct, not a newtype: with `unwrap_newtypes` enabled
// (spec 05 file header) ron would otherwise reject the explicit `Patterns({...})` wrapper.
impl<'de> Deserialize<'de> for Patterns {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Patterns;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("Patterns({ ... })")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Patterns, A::Error> {
                let map = seq.next_element()?.ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                Ok(Patterns(map))
            }
        }
        d.deserialize_tuple_struct("Patterns", 1, V)
    }
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct PatternCfg {
    #[serde(default)]
    pub id_pool: IdPoolCfg,
    pub components: Vec<String>,
    /// Optional components: start absent, added/removed per instance at runtime (M4).
    #[serde(default)]
    pub optional: Vec<String>,
    #[serde(default)]
    pub default: Storage,
    #[serde(default)]
    pub storage: BTreeMap<String, Storage>,
    #[serde(default)]
    pub adapt: Option<AdaptCfg>,
    /// Singleton scope (spec 10 §7.1): `Global`, `Team(names: [...])`, `Player(max: n)`.
    #[serde(default)]
    pub scope: Option<crate::gameplay::ScopeCfg>,
    /// Template of the engine-created singletons (Global, Team) or of joining players.
    #[serde(default)]
    pub template: Option<String>,
    /// Pooled instance reuse (spec 10 §6.2).
    #[serde(default)]
    pub pool: Option<crate::gameplay::PoolCfg>,
    /// Instances whose ids and blocks are claimed at load (spec 10 §6.3).
    #[serde(default)]
    pub reserve: u32,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct IdPoolCfg {
    pub name: Option<String>,
    pub extent_pages: u32,
    pub reuse: Reuse,
}
impl Default for IdPoolCfg {
    fn default() -> Self {
        IdPoolCfg { name: None, extent_pages: 16, reuse: Reuse::Lowest }
    }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    Lowest,
    Fifo,
    Never,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    SoA,
    AoS,
}

/// Block format of a component within a pattern (spec 05 §5).
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub enum Storage {
    Linear1 {
        #[serde(default)]
        block_order: Option<u8>,
        #[serde(default)]
        layout: Option<Layout>,
    },
    LinearN {
        repeat: u32,
        #[serde(default)]
        counted: Option<bool>,
        #[serde(default)]
        block_order: Option<u8>,
        #[serde(default)]
        layout: Option<Layout>,
    },
    Lookup1 {
        #[serde(default)]
        block_order: Option<u8>,
    },
    LookupN {
        #[serde(default)]
        block_order: Option<u8>,
    },
    Spatial {
        domain: String,
        #[serde(default)]
        group: Vec<String>,
        #[serde(default)]
        block_order: Option<u8>,
    },
}

impl Default for Storage {
    fn default() -> Self {
        Storage::Linear1 { block_order: None, layout: None }
    }
}

impl Storage {
    pub fn name(&self) -> &'static str {
        match self {
            Storage::Linear1 { .. } => "Linear1",
            Storage::LinearN { .. } => "LinearN",
            Storage::Lookup1 { .. } => "Lookup1",
            Storage::LookupN { .. } => "LookupN",
            Storage::Spatial { .. } => "Spatial",
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct AdaptCfg {
    pub to_lookup_below: f64,
    pub to_linear_above: f64,
    pub hold_frames: u32,
}

// ---------------------------------------------------------------------------------------------
// pipeline.ron (spec 05 §7)
// ---------------------------------------------------------------------------------------------
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct Pipeline {
    /// Ordered phases. Empty: phases in the order jobs first use them.
    pub phases: Vec<String>,
    /// Phases whose levels run several times per frame (substeps, spec 08 §4.1): name -> count.
    pub repeat: std::collections::BTreeMap<String, u32>,
    pub ambiguity: Ambiguity,
    pub dependency_granularity: DependencyGranularity,
    pub write_granularity: WriteGranularity,
    pub deterministic: bool,
    pub sync: SyncCfg,
    /// Project clocks besides real, game, world and ui (spec 09 §3), parents first.
    pub clocks: Vec<ClockCfg>,
    /// Phase -> clock; unlisted phases run on `game`.
    pub phase_clocks: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClockCfg {
    pub name: String,
    pub parent: String,
}

impl Default for Pipeline {
    fn default() -> Self {
        Pipeline {
            phases: Vec::new(),
            repeat: Default::default(),
            ambiguity: Ambiguity::Error,
            dependency_granularity: DependencyGranularity::Job,
            write_granularity: WriteGranularity::Field,
            deterministic: true,
            sync: SyncCfg::default(),
            clocks: Vec::new(),
            phase_clocks: Default::default(),
        }
    }
}

/// What to do with two conflicting jobs in one phase that have no order (spec 03 §4.1).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ambiguity {
    Error,
    Warn,
    DeclarationOrder,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyGranularity {
    Job,
    Block,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteGranularity {
    Field,
    Component,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields, default)]
pub struct SyncCfg {
    pub force_after: Vec<String>,
}
