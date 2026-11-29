//! Compiled schema: binary format stored in a Definition block, a zero-copy reader (no alloc),
//! and (feature `std`) a builder (spec 01 §3).
//!
//! Layout: SchemaHeader | ComponentDef[] | FieldDef[] | PatternDef[] | PatternComp[] |
//!         strings | default bytes
//! Component 0 = `core.generation { value: u32 }`, component 1 = `core.pattern { value: u16 }`.
//! Pattern 0 = `none` (dead instance). User components and patterns follow.

pub const SCHEMA_MAGIC: u32 = u32::from_le_bytes(*b"SESC");
/// v3 (M6a): spatial domain table; v4 (A0/A1): asset types and the animation channel table.
/// v2 and v3 schemas still parse.
pub const SCHEMA_VERSION: u32 = 4;

/// `PatternComp::flags`: the component is optional (added/removed per instance at runtime).
pub const PCOMP_OPTIONAL: u8 = 1;
/// `PatternComp::flags`: LinearN with a per-instance `used` count (M4e).
pub const PCOMP_COUNTED: u8 = 2;
/// `PatternComp::flags`: the component belongs to the pattern's spatial group (M6a).
pub const PCOMP_GROUP: u8 = 4;
/// `ComponentDef::flags`: the component is an command type (M4c): never stored in patterns,
/// recorded by jobs into transient per-frame streams. Bits 8..16 hold the key field index + 1
/// (0 = unkeyed): an `InstanceRef` field that routes the command to its target's `Commands`.
pub const COMP_COMMAND: u32 = 1;
/// `ComponentDef::flags`: the entry is an asset type (A0, spec 09 §4.4): read-only blobs of its
/// struct that the host uploads and jobs read through `Asset<T>`; never stored in patterns.
pub const COMP_ASSET: u32 = 2;
pub const CORE_GENERATION: u32 = 0;
pub const CORE_PATTERN: u32 = 1;
pub const PATTERN_NONE: u16 = 0;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    U64 = 4,
    I8 = 5,
    I16 = 6,
    I32 = 7,
    I64 = 8,
    F16 = 9,
    F32 = 10,
    F64 = 11,
    Bool32 = 12,
}

impl Scalar {
    pub fn size(self) -> usize {
        match self {
            Scalar::U8 | Scalar::I8 => 1,
            Scalar::U16 | Scalar::I16 | Scalar::F16 => 2,
            Scalar::U32 | Scalar::I32 | Scalar::F32 | Scalar::Bool32 => 4,
            Scalar::U64 | Scalar::I64 | Scalar::F64 => 8,
        }
    }
    pub fn from_u8(v: u8) -> Option<Scalar> {
        Some(match v {
            1 => Scalar::U8,
            2 => Scalar::U16,
            3 => Scalar::U32,
            4 => Scalar::U64,
            5 => Scalar::I8,
            6 => Scalar::I16,
            7 => Scalar::I32,
            8 => Scalar::I64,
            9 => Scalar::F16,
            10 => Scalar::F32,
            11 => Scalar::F64,
            12 => Scalar::Bool32,
            _ => return None,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SchemaHeader {
    pub magic: u32,
    pub version: u32,
    pub epoch: u32,
    pub comp_count: u32,
    pub field_count: u32,
    pub pattern_count: u32,
    pub pattern_comp_count: u32,
    pub strings_len: u32,
    pub defaults_len: u32,
    pub total_len: u32,
    /// Spatial domains (v3); the table follows the defaults, 4-byte aligned.
    pub domain_count: u32,
    /// Animation channels (v4); the table follows the domains.
    pub channel_count: u32,
}

/// Interpolation of an animation channel (spec 09 §4.5).
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Interp {
    /// Numbers, vectors and matrices of f32: `a + (b - a) * s`.
    Linear = 0,
    /// Quaternions (F32x4): slerp between keys, normalized blends.
    Rotation = 1,
    /// The key at or before the time (integers, flags, InstanceRefs).
    Step = 2,
    /// Like Linear, through the keys on a Catmull-Rom curve (tangents from the neighbor keys).
    Cubic = 3,
}

impl Interp {
    pub fn from_u8(v: u8) -> Option<Interp> {
        Some(match v {
            0 => Interp::Linear,
            1 => Interp::Rotation,
            2 => Interp::Step,
            3 => Interp::Cubic,
            _ => return None,
        })
    }
}

/// `ChannelDef::flags`: sampling records `AnimEvent` commands for the keys it crosses.
pub const CHANNEL_EVENTS: u8 = 1;

/// An animation channel (A1, spec 09 §4.1): an animatable field, its interpolation and the
/// generated types that carry it (contribution command, clip keys, animator and track).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelDef {
    /// The animated field.
    pub comp: u32,
    pub field: u16,
    pub interp: u8,
    pub flags: u8,
    /// Contribution command `Anim_<C>_<f>` (keyed by the target).
    pub command: u32,
    /// Clip key asset type `AnimKey_<C>_<f>`.
    pub keys: u32,
    /// Components `Animator_<C>_<f>` and `Track_<C>_<f>`.
    pub animator: u32,
    pub track: u32,
    /// Phase of the generated track samplers.
    pub phase_off: u32,
    pub phase_len: u16,
    pub _pad: u16,
}
const _: () = assert!(size_of::<ChannelDef>() == 32);

impl ChannelDef {
    pub fn interp(&self) -> Interp {
        Interp::from_u8(self.interp).unwrap_or(Interp::Step)
    }
    pub fn events(&self) -> bool {
        self.flags & CHANNEL_EVENTS != 0
    }
}

/// A spatial domain (spec 01 §5.5, M6a): an implicit grid of `cell_size` cells over `bounds`,
/// keyed by a `dims`-lane f32 field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DomainDef {
    pub name_off: u32,
    pub name_len: u16,
    pub dims: u8,
    pub _pad0: u8,
    pub key_comp: u32,
    pub key_field: u16,
    pub _pad1: u16,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub cell_size: f32,
    pub split_at: u32,
    pub merge_threshold: f32,
    pub _pad2: [u32; 3],
}
const _: () = assert!(size_of::<DomainDef>() == 64);

impl DomainDef {
    /// Cells per axis (at least 1).
    pub fn cells(&self, axis: usize) -> u32 {
        let x = (self.max[axis] - self.min[axis]) / self.cell_size; // no_std: ceil by hand
        let t = x as u32;
        (if (t as f32) < x { t + 1 } else { t }).max(1)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ComponentDef {
    pub name_off: u32,
    pub name_len: u16,
    pub field_count: u16,
    pub first_field: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FieldDef {
    pub name_off: u32,
    pub name_len: u16,
    pub scalar: u8,
    pub lanes: u8,
    pub size: u16,
    pub _pad: u16,
    pub default_off: u32, // u32::MAX = zero default
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PatternDef {
    pub name_off: u32,
    pub name_len: u16,
    pub comp_count: u16,
    pub first_comp: u32,
    pub block_order: u8,
    pub extent_pages_log2: u8,
    pub reuse: u8,
    /// Spatial domain + 1 (0 = none) (v3).
    pub domain: u8,
}

/// One component of a pattern: storage format (`block::Format` as u8) and flags.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PatternComp {
    pub comp: u32,
    pub format: u8,
    pub flags: u8,
    /// LinearN: elements per instance (0 or 1 = one, as for LF1/LK1).
    pub repeat: u16,
}

impl PatternComp {
    pub fn optional(&self) -> bool {
        self.flags & PCOMP_OPTIONAL != 0
    }
    /// Elements per instance (LinearN `repeat`, otherwise 1).
    pub fn repeat(&self) -> u32 {
        self.repeat.max(1) as u32
    }
    /// Member of the pattern's spatial group (snapshotted into the domain index).
    pub fn grouped(&self) -> bool {
        self.flags & PCOMP_GROUP != 0
    }
    /// LinearN with a per-instance `used` count.
    pub fn counted(&self) -> bool {
        self.flags & PCOMP_COUNTED != 0
    }
    pub fn is_lookup(&self) -> bool {
        self.format == crate::block::Format::Lk1 as u8
    }
    /// LookupN: a variable-length list per instance (M4f).
    pub fn is_list(&self) -> bool {
        self.format == crate::block::Format::Lkn as u8
    }
}

const _: () = assert!(size_of::<SchemaHeader>() == 48);
const _: () = assert!(size_of::<PatternComp>() == 8);
const _: () = assert!(size_of::<ComponentDef>() == 16);
const _: () = assert!(size_of::<FieldDef>() == 16);
const _: () = assert!(size_of::<PatternDef>() == 16);

/// Zero-copy view of a compiled schema.
#[derive(Clone, Copy)]
pub struct Schema<'a> {
    bytes: &'a [u8],
    pub hdr: SchemaHeader,
    comps_off: usize,
    fields_off: usize,
    patterns_off: usize,
    pcomps_off: usize,
    strings_off: usize,
    defaults_off: usize,
    domains_off: usize,
    channels_off: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaError {
    Truncated,
    BadMagic,
    BadVersion,
}

fn rd<T: Copy>(b: &[u8], off: usize) -> T {
    assert!(off + size_of::<T>() <= b.len());
    unsafe { core::ptr::read_unaligned(b.as_ptr().add(off) as *const T) }
}

impl<'a> Schema<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Schema<'a>, SchemaError> {
        if bytes.len() < size_of::<SchemaHeader>() {
            return Err(SchemaError::Truncated);
        }
        let hdr: SchemaHeader = rd(bytes, 0);
        if hdr.magic != SCHEMA_MAGIC {
            return Err(SchemaError::BadMagic);
        }
        if !(2..=SCHEMA_VERSION).contains(&hdr.version) {
            return Err(SchemaError::BadVersion);
        }
        let comps_off = size_of::<SchemaHeader>();
        let fields_off = comps_off + hdr.comp_count as usize * 16;
        let patterns_off = fields_off + hdr.field_count as usize * 16;
        let pcomps_off = patterns_off + hdr.pattern_count as usize * 16;
        let strings_off = pcomps_off + hdr.pattern_comp_count as usize * 8;
        let defaults_off = strings_off + hdr.strings_len as usize;
        let domains_off = (defaults_off + hdr.defaults_len as usize).next_multiple_of(4);
        let domains = if hdr.version >= 3 { hdr.domain_count as usize } else { 0 };
        let channels_off = domains_off + domains * size_of::<DomainDef>();
        let channels = if hdr.version >= 4 { hdr.channel_count as usize } else { 0 };
        if defaults_off + hdr.defaults_len as usize > bytes.len()
            || hdr.total_len as usize > bytes.len()
            || channels_off + channels * size_of::<ChannelDef>() > bytes.len()
        {
            return Err(SchemaError::Truncated);
        }
        let mut hdr = hdr;
        hdr.domain_count = domains as u32;
        hdr.channel_count = channels as u32;
        Ok(Schema { bytes, hdr, comps_off, fields_off, patterns_off, pcomps_off, strings_off, defaults_off, domains_off, channels_off })
    }

    pub fn bytes(&self) -> &'a [u8] {
        &self.bytes[..self.hdr.total_len as usize]
    }
    pub fn component_count(&self) -> u32 {
        self.hdr.comp_count
    }
    pub fn pattern_count(&self) -> u32 {
        self.hdr.pattern_count
    }
    pub fn component(&self, c: u32) -> ComponentDef {
        assert!(c < self.hdr.comp_count);
        rd(self.bytes, self.comps_off + c as usize * 16)
    }
    /// True for command types (`COMP_COMMAND`).
    pub fn is_command(&self, c: u32) -> bool {
        self.component(c).flags & COMP_COMMAND != 0
    }
    /// True for asset types (`COMP_ASSET`, A0).
    pub fn is_asset(&self, c: u32) -> bool {
        self.component(c).flags & COMP_ASSET != 0
    }
    /// Command and asset types: struct types that are never stored in patterns.
    pub fn is_type_only(&self, c: u32) -> bool {
        self.component(c).flags & (COMP_COMMAND | COMP_ASSET) != 0
    }
    /// C layout (`-fvk-use-c-layout`) of component `c`'s struct: fields aligned to their scalar
    /// size, the stride to the largest. The element size of asset blobs and command records.
    pub fn c_stride(&self, c: u32) -> usize {
        let cd = self.component(c);
        let (mut off, mut align) = (0usize, 1usize);
        for i in 0..cd.field_count as u32 {
            let f = self.component_field(c, i);
            let a = Scalar::from_u8(f.scalar).map_or(1, |s| s.size());
            off = off.next_multiple_of(a) + f.size as usize;
            align = align.max(a);
        }
        off.next_multiple_of(align).max(1)
    }
    /// Key field index of a keyed command type.
    pub fn command_key(&self, c: u32) -> Option<u32> {
        let k = (self.component(c).flags >> 8) & 0xFF;
        (self.is_command(c) && k != 0).then(|| k - 1)
    }
    pub fn field(&self, global: u32) -> FieldDef {
        assert!(global < self.hdr.field_count);
        rd(self.bytes, self.fields_off + global as usize * 16)
    }
    /// Field `i` of component `c`.
    pub fn component_field(&self, c: u32, i: u32) -> FieldDef {
        let cd = self.component(c);
        assert!(i < cd.field_count as u32);
        self.field(cd.first_field + i)
    }
    pub fn pattern(&self, p: u16) -> PatternDef {
        assert!((p as u32) < self.hdr.pattern_count);
        rd(self.bytes, self.patterns_off + p as usize * 16)
    }
    /// All component entries of pattern `p`, required and optional (core streams are implicit).
    pub fn pattern_entries(&self, p: u16) -> impl Iterator<Item = PatternComp> + 'a {
        let pd = self.pattern(p);
        let (b, off) = (self.bytes, self.pcomps_off);
        (0..pd.comp_count as usize).map(move |i| rd::<PatternComp>(b, off + (pd.first_comp as usize + i) * 8))
    }
    /// Required (non-optional) component ids of pattern `p`.
    pub fn pattern_components(&self, p: u16) -> impl Iterator<Item = u32> + 'a {
        self.pattern_entries(p).filter(|e| !e.optional()).map(|e| e.comp)
    }
    /// The entry of component `c` in pattern `p`, if the pattern has it (required or optional).
    pub fn pattern_entry(&self, p: u16, c: u32) -> Option<PatternComp> {
        self.pattern_entries(p).find(|e| e.comp == c)
    }
    pub fn str(&self, off: u32, len: u16) -> &'a str {
        let s = &self.bytes[self.strings_off + off as usize..self.strings_off + off as usize + len as usize];
        core::str::from_utf8(s).unwrap_or("?")
    }
    pub fn component_name(&self, c: u32) -> &'a str {
        let d = self.component(c);
        self.str(d.name_off, d.name_len)
    }
    pub fn pattern_name(&self, p: u16) -> &'a str {
        let d = self.pattern(p);
        self.str(d.name_off, d.name_len)
    }
    pub fn field_name(&self, f: &FieldDef) -> &'a str {
        self.str(f.name_off, f.name_len)
    }
    pub fn default_bytes(&self, f: &FieldDef) -> Option<&'a [u8]> {
        (f.default_off != u32::MAX).then(|| {
            let o = self.defaults_off + f.default_off as usize;
            &self.bytes[o..o + f.size as usize]
        })
    }
    pub fn find_component(&self, name: &str) -> Option<u32> {
        (0..self.hdr.comp_count).find(|&c| self.component_name(c) == name)
    }
    /// Spatial domains (M6a).
    pub fn domain_count(&self) -> u32 {
        self.hdr.domain_count
    }
    pub fn domain(&self, d: u32) -> DomainDef {
        assert!(d < self.hdr.domain_count);
        rd(self.bytes, self.domains_off + d as usize * size_of::<DomainDef>())
    }
    pub fn domain_name(&self, d: u32) -> &'a str {
        let dd = self.domain(d);
        self.str(dd.name_off, dd.name_len)
    }
    pub fn find_domain(&self, name: &str) -> Option<u32> {
        (0..self.hdr.domain_count).find(|&d| self.domain_name(d) == name)
    }
    /// Animation channels (A1).
    pub fn channel_count(&self) -> u32 {
        self.hdr.channel_count
    }
    pub fn channel(&self, k: u32) -> ChannelDef {
        assert!(k < self.hdr.channel_count);
        rd(self.bytes, self.channels_off + k as usize * size_of::<ChannelDef>())
    }
    /// Phase of channel `k`'s generated track samplers.
    pub fn channel_phase(&self, k: u32) -> &'a str {
        let c = self.channel(k);
        self.str(c.phase_off, c.phase_len)
    }
    /// The channel animating field `field` of component `comp`.
    pub fn find_channel(&self, comp: u32, field: u16) -> Option<u32> {
        (0..self.hdr.channel_count).find(|&k| {
            let c = self.channel(k);
            c.comp == comp && c.field == field
        })
    }
    /// The channel whose contribution command is `command`.
    pub fn channel_of_command(&self, command: u32) -> Option<u32> {
        (0..self.hdr.channel_count).find(|&k| self.channel(k).command == command)
    }
    /// The spatial domain pattern `p` is indexed in.
    pub fn pattern_domain(&self, p: u16) -> Option<u32> {
        let d = self.pattern(p).domain;
        (d != 0).then(|| d as u32 - 1)
    }
    pub fn find_pattern(&self, name: &str) -> Option<u16> {
        (0..self.hdr.pattern_count as u16).find(|&p| self.pattern_name(p) == name)
    }
    /// Resolves `"Component.field"` to (component id, field index within the component).
    pub fn find_field(&self, path: &str) -> Option<(u32, u32)> {
        let (cn, fname) = path.rsplit_once('.')?;
        let c = self.find_component(cn)?;
        let cd = self.component(c);
        (0..cd.field_count as u32).find(|&i| self.field_name(&self.component_field(c, i)) == fname).map(|i| (c, i))
    }
}

// ---------------------------------------------------------------------------------------------
// Builder (load time, may allocate)
// ---------------------------------------------------------------------------------------------
#[cfg(feature = "std")]
mod builder {
    extern crate std;
    use super::*;
    use std::string::{String, ToString};
    use std::vec::Vec;
    use std::{format, vec};

    #[derive(Clone, Debug)]
    pub struct FieldSpec {
        pub name: String,
        pub scalar: Scalar,
        pub lanes: u8,
        pub default: Option<Vec<u8>>,
    }

    impl FieldSpec {
        pub fn new(name: &str, scalar: Scalar, lanes: u8) -> FieldSpec {
            FieldSpec { name: name.to_string(), scalar, lanes, default: None }
        }
        /// Default value as raw little-endian bytes (must be `scalar.size() * lanes` long).
        pub fn default_bytes(mut self, b: &[u8]) -> FieldSpec {
            self.default = Some(b.to_vec());
            self
        }
        pub fn default_f32(self, v: &[f32]) -> FieldSpec {
            let b: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            self.default_bytes(&b)
        }
        pub fn default_u32(self, v: &[u32]) -> FieldSpec {
            let b: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            self.default_bytes(&b)
        }
    }

    #[derive(Clone, Debug)]
    pub struct PatternSpec {
        pub name: String,
        pub components: Vec<String>,
        /// Components instances may gain or lose at runtime (absent after spawn).
        pub optional: Vec<String>,
        /// Components stored as Lookup1 (sparse); the rest are Linear1.
        pub lookup: Vec<String>,
        /// Components stored as LinearN: (name, repeat, counted) (M4e).
        pub linear_n: Vec<(String, u16, bool)>,
        /// Components stored as LookupN: a variable-length list per instance (M4f).
        pub lookup_n: Vec<String>,
        /// Spatial domain the pattern is indexed in, and its group components (M6a).
        pub spatial: Option<(String, Vec<String>)>,
        pub block_order: u8,
        pub extent_pages: u32,
    }

    impl PatternSpec {
        pub fn new(name: &str, components: &[&str]) -> PatternSpec {
            PatternSpec {
                name: name.to_string(),
                components: components.iter().map(|s| s.to_string()).collect(),
                optional: Vec::new(),
                lookup: Vec::new(),
                linear_n: Vec::new(),
                lookup_n: Vec::new(),
                spatial: None,
                block_order: 16,
                extent_pages: 16,
            }
        }
        pub fn block_order(mut self, o: u8) -> PatternSpec {
            self.block_order = o;
            self
        }
        pub fn extent_pages(mut self, p: u32) -> PatternSpec {
            self.extent_pages = p;
            self
        }
        pub fn optional(mut self, comps: &[&str]) -> PatternSpec {
            self.optional.extend(comps.iter().map(|s| s.to_string()));
            self
        }
        pub fn lookup1(mut self, comps: &[&str]) -> PatternSpec {
            self.lookup.extend(comps.iter().map(|s| s.to_string()));
            self
        }
        /// Indexes the pattern's instances in spatial domain `domain`; `group` components are
        /// snapshotted with the key for neighbor queries.
        pub fn spatial(mut self, domain: &str, group: &[&str]) -> PatternSpec {
            self.spatial = Some((domain.to_string(), group.iter().map(|s| s.to_string()).collect()));
            self
        }
        /// Stores `comps` as LookupN: a variable-length list of elements per instance.
        pub fn lookup_n(mut self, comps: &[&str]) -> PatternSpec {
            self.lookup_n.extend(comps.iter().map(|s| s.to_string()));
            self
        }
        /// Stores `comp` as LinearN: `repeat` elements per instance, optionally `counted`.
        pub fn linear_n(mut self, comp: &str, repeat: u16, counted: bool) -> PatternSpec {
            self.linear_n.push((comp.to_string(), repeat, counted));
            self
        }
    }

    /// A spatial domain declaration (M6a).
    #[derive(Clone, Debug)]
    pub struct DomainSpec {
        pub name: String,
        pub dims: u8,
        /// `"Component.field"`, f32 with `dims` lanes.
        pub key: String,
        pub min: [f32; 3],
        pub max: [f32; 3],
        /// Finest cell edge, a power of two (world units).
        pub cell_size: f32,
        pub split_at: u32,
        pub merge_threshold: f32,
    }

    /// What a schema entry is.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Kind {
        Component,
        /// A command type and its key field.
        Command(Option<String>),
        Asset,
    }

    /// An animation channel declaration (A1): the field and the names of its generated types,
    /// which must be declared too (se-schema generates them from `animation`).
    #[derive(Clone, Debug)]
    pub struct ChannelSpec {
        /// `"Component.field"`.
        pub field: String,
        pub interp: Interp,
        pub events: bool,
        pub phase: String,
        pub command: String,
        pub keys: String,
        pub animator: String,
        pub track: String,
    }

    #[derive(Default)]
    pub struct SchemaBuilder {
        domains: Vec<DomainSpec>,
        comps: Vec<(String, Vec<FieldSpec>, Kind)>,
        patterns: Vec<PatternSpec>,
        channels: Vec<ChannelSpec>,
        epoch: u32,
    }

    impl SchemaBuilder {
        pub fn new() -> SchemaBuilder {
            SchemaBuilder::default()
        }
        pub fn epoch(mut self, e: u32) -> SchemaBuilder {
            self.epoch = e;
            self
        }
        /// A component with fields; an empty field list declares a tag (presence-only) component.
        pub fn component(mut self, name: &str, fields: Vec<FieldSpec>) -> SchemaBuilder {
            self.comps.push((name.to_string(), fields, Kind::Component));
            self
        }
        /// An asset type (A0): host-uploaded blobs of this struct, read by jobs through `Asset<T>`.
        pub fn asset(mut self, name: &str, fields: Vec<FieldSpec>) -> SchemaBuilder {
            self.comps.push((name.to_string(), fields, Kind::Asset));
            self
        }
        /// An animation channel (A1).
        pub fn channel(mut self, c: ChannelSpec) -> SchemaBuilder {
            self.channels.push(c);
            self
        }
        /// An command type (M4c). `key` names an `InstanceRef` field that routes commands to an `Commands`.
        pub fn command(mut self, name: &str, fields: Vec<FieldSpec>, key: Option<&str>) -> SchemaBuilder {
            self.comps.push((name.to_string(), fields, Kind::Command(key.map(str::to_string))));
            self
        }
        pub fn domain(mut self, d: DomainSpec) -> SchemaBuilder {
            self.domains.push(d);
            self
        }
        pub fn pattern(mut self, p: PatternSpec) -> SchemaBuilder {
            self.patterns.push(p);
            self
        }

        pub fn build(self) -> Result<Vec<u8>, String> {
            let mut comps = vec![
                ("core.generation".to_string(), vec![FieldSpec::new("value", Scalar::U32, 1)], Kind::Component),
                ("core.pattern".to_string(), vec![FieldSpec::new("value", Scalar::U16, 1)], Kind::Component),
            ];
            comps.extend(self.comps);
            let mut patterns = vec![PatternSpec::new("none", &[])];
            patterns.extend(self.patterns);

            let mut strings: Vec<u8> = Vec::new();
            let mut defaults: Vec<u8> = Vec::new();
            let mut intern = |s: &str| -> Result<(u32, u16), String> {
                if s.len() > u16::MAX as usize {
                    return Err(format!("name too long: {s}"));
                }
                let off = strings.len() as u32;
                strings.extend_from_slice(s.as_bytes());
                Ok((off, s.len() as u16))
            };

            let mut cdefs = Vec::new();
            let mut fdefs = Vec::new();
            for (i, (name, fields, command)) in comps.iter().enumerate() {
                if comps[..i].iter().any(|(n, _, _)| n == name) {
                    return Err(format!("duplicate component {name}"));
                }
                let (no, nl) = intern(name)?;
                let first = fdefs.len() as u32;
                for (j, f) in fields.iter().enumerate() {
                    if fields[..j].iter().any(|g| g.name == f.name) {
                        return Err(format!("duplicate field {name}.{}", f.name));
                    }
                    if f.lanes == 0 || f.lanes > 16 {
                        return Err(format!("{name}.{}: lanes must be 1..=16", f.name));
                    }
                    let size = f.scalar.size() * f.lanes as usize;
                    let default_off = match &f.default {
                        Some(d) if d.len() != size => {
                            return Err(format!("{name}.{}: default has {} bytes, field has {size}", f.name, d.len()));
                        }
                        Some(d) => {
                            let o = defaults.len() as u32;
                            defaults.extend_from_slice(d);
                            o
                        }
                        None => u32::MAX,
                    };
                    let (fo, fl) = intern(&f.name)?;
                    fdefs.push(FieldDef {
                        name_off: fo,
                        name_len: fl,
                        scalar: f.scalar as u8,
                        lanes: f.lanes,
                        size: size as u16,
                        _pad: 0,
                        default_off,
                    });
                }
                let flags = match command {
                    Kind::Component => 0,
                    Kind::Asset => COMP_ASSET,
                    Kind::Command(None) => COMP_COMMAND,
                    Kind::Command(Some(key)) => {
                        let k = fields
                            .iter()
                            .position(|f| &f.name == key)
                            .ok_or_else(|| format!("command {name}: key field {key} does not exist"))?;
                        if fields[k].scalar != Scalar::U64 || fields[k].lanes != 1 {
                            return Err(format!("command {name}: key field {key} must be an InstanceRef"));
                        }
                        COMP_COMMAND | ((k as u32 + 1) << 8)
                    }
                };
                if *command != Kind::Component && fields.is_empty() {
                    return Err(format!("command or asset type {name} needs at least one field"));
                }
                cdefs.push(ComponentDef { name_off: no, name_len: nl, field_count: fields.len() as u16, first_field: first, flags });
            }

            let mut pdefs = Vec::new();
            let mut pcomps: Vec<PatternComp> = Vec::new();
            for (i, p) in patterns.iter().enumerate() {
                if patterns[..i].iter().any(|q| q.name == p.name) {
                    return Err(format!("duplicate pattern {}", p.name));
                }
                if !p.extent_pages.is_power_of_two() || p.extent_pages > 1 << 15 {
                    return Err(format!("pattern {}: extent_pages must be a power of two", p.name));
                }
                let (po, pl) = intern(&p.name)?;
                let first = pcomps.len() as u32;
                for (c, optional) in p.components.iter().map(|c| (c, false)).chain(p.optional.iter().map(|c| (c, true))) {
                    let id =
                        comps.iter().position(|(n, _, _)| n == c).ok_or_else(|| format!("pattern {}: unknown component {c}", p.name))?;
                    if id < 2 {
                        return Err(format!("pattern {}: core components are implicit", p.name));
                    }
                    if comps[id].2 != Kind::Component {
                        return Err(format!("pattern {}: {c} is a command or asset type, not a component", p.name));
                    }
                    if pcomps[first as usize..].iter().any(|e| e.comp == id as u32) {
                        return Err(format!("pattern {}: component {c} listed twice", p.name));
                    }
                    let n = p.linear_n.iter().find(|l| &l.0 == c);
                    let list = p.lookup_n.contains(c);
                    if list && (n.is_some() || p.lookup.contains(c)) {
                        return Err(format!("pattern {}: {c} has more than one storage format", p.name));
                    }
                    let format = if list {
                        crate::block::Format::Lkn
                    } else if p.lookup.contains(c) {
                        crate::block::Format::Lk1
                    } else if n.is_some() {
                        crate::block::Format::Lfn
                    } else {
                        crate::block::Format::Lf1
                    } as u8;
                    let (repeat, counted) = n.map_or((1, false), |l| (l.1, l.2));
                    if repeat == 0 || repeat > 4096 {
                        return Err(format!("pattern {}: {c}: LinearN repeat must be 1..=4096", p.name));
                    }
                    if n.is_some() && p.lookup.contains(c) {
                        return Err(format!("pattern {}: {c} is both Lookup1 and LinearN", p.name));
                    }
                    let grouped = p.spatial.as_ref().is_some_and(|(_, g)| g.contains(c));
                    let flags = if optional { PCOMP_OPTIONAL } else { 0 }
                        | if counted { PCOMP_COUNTED } else { 0 }
                        | if grouped { PCOMP_GROUP } else { 0 };
                    pcomps.push(PatternComp { comp: id as u32, format, flags, repeat });
                }
                if let Some((c, _, _)) = p.linear_n.iter().find(|l| !p.components.contains(&l.0) && !p.optional.contains(&l.0)) {
                    return Err(format!("pattern {}: LinearN component {c} is not one of its components", p.name));
                }
                if let Some(c) = p.lookup_n.iter().find(|c| !p.components.contains(c) && !p.optional.contains(c)) {
                    return Err(format!("pattern {}: LookupN component {c} is not one of its components", p.name));
                }
                if let Some(c) = p.lookup.iter().find(|c| !p.components.contains(c) && !p.optional.contains(c)) {
                    return Err(format!("pattern {}: lookup1 component {c} is not one of its components", p.name));
                }
                pdefs.push(PatternDef {
                    name_off: po,
                    name_len: pl,
                    comp_count: (p.components.len() + p.optional.len()) as u16,
                    first_comp: first,
                    block_order: p.block_order,
                    extent_pages_log2: p.extent_pages.trailing_zeros() as u8,
                    reuse: 0,
                    domain: match &p.spatial {
                        None => 0,
                        Some((d, group)) => {
                            let di = self
                                .domains
                                .iter()
                                .position(|x| &x.name == d)
                                .ok_or_else(|| format!("pattern {}: unknown spatial domain {d}", p.name))?;
                            if let Some(g) = group.iter().find(|g| !p.components.contains(g)) {
                                return Err(format!("pattern {}: spatial group component {g} is not a required component", p.name));
                            }
                            let key_comp = self.domains[di].key.split('.').next().unwrap_or("").to_string();
                            if !p.components.contains(&key_comp) {
                                return Err(format!("pattern {}: domain {d} needs its key component {key_comp}", p.name));
                            }
                            di as u8 + 1
                        }
                    },
                });
            }
            // spatial domains
            let mut ddefs = Vec::new();
            for (i, d) in self.domains.iter().enumerate() {
                if self.domains[..i].iter().any(|x| x.name == d.name) {
                    return Err(format!("duplicate spatial domain {}", d.name));
                }
                if !(2..=3).contains(&d.dims) {
                    return Err(format!("domain {}: dims must be 2 or 3", d.name));
                }
                let (kc, kf) = d.key.split_once('.').ok_or_else(|| format!("domain {}: key must be \"Component.field\"", d.name))?;
                let ci =
                    comps.iter().position(|(n, _, _)| n == kc).ok_or_else(|| format!("domain {}: unknown key component {kc}", d.name))?;
                let fi = comps[ci]
                    .1
                    .iter()
                    .position(|f| f.name == kf)
                    .ok_or_else(|| format!("domain {}: unknown key field {}", d.name, d.key))?;
                let kfs = &comps[ci].1[fi];
                if kfs.scalar != Scalar::F32 || kfs.lanes != d.dims {
                    return Err(format!("domain {}: key {} must be F32x{}", d.name, d.key, d.dims));
                }
                if !(d.cell_size > 0.0 && d.cell_size.log2().fract() == 0.0) {
                    return Err(format!("domain {}: cell_size must be a power of two", d.name));
                }
                if (0..d.dims as usize).any(|a| d.max[a] <= d.min[a]) {
                    return Err(format!("domain {}: bounds are empty", d.name));
                }
                let (no, nl) = intern(&d.name)?;
                ddefs.push(DomainDef {
                    name_off: no,
                    name_len: nl,
                    dims: d.dims,
                    key_comp: ci as u32,
                    key_field: fi as u16,
                    min: d.min,
                    max: d.max,
                    cell_size: d.cell_size,
                    split_at: d.split_at,
                    merge_threshold: d.merge_threshold,
                    ..Default::default()
                });
            }
            if pdefs.len() > u16::MAX as usize {
                return Err("too many patterns".into());
            }
            // animation channels: the field and its generated types
            let mut chdefs: Vec<ChannelDef> = Vec::new();
            for ch in &self.channels {
                let find = |n: &str, kind: &Kind| -> Result<u32, String> {
                    let i = comps.iter().position(|x| x.0 == n).ok_or_else(|| format!("channel {}: no type {n}", ch.field))?;
                    let ok = match kind {
                        Kind::Command(_) => matches!(comps[i].2, Kind::Command(Some(_))),
                        k => comps[i].2 == *k,
                    };
                    if !ok {
                        return Err(format!("channel {}: {n} has the wrong kind", ch.field));
                    }
                    Ok(i as u32)
                };
                let (cn, fname) = ch.field.rsplit_once('.').ok_or_else(|| format!("channel {}: must be \"Component.field\"", ch.field))?;
                let ci = find(cn, &Kind::Component)?;
                let fi = comps[ci as usize]
                    .1
                    .iter()
                    .position(|f| f.name == fname)
                    .ok_or_else(|| format!("channel {}: unknown field", ch.field))?;
                if chdefs.iter().any(|d| d.comp == ci && d.field == fi as u16) {
                    return Err(format!("channel {} declared twice", ch.field));
                }
                let (po, pl) = intern(&ch.phase)?;
                chdefs.push(ChannelDef {
                    comp: ci,
                    field: fi as u16,
                    interp: ch.interp as u8,
                    flags: if ch.events { CHANNEL_EVENTS } else { 0 },
                    command: find(&ch.command, &Kind::Command(None))?,
                    keys: find(&ch.keys, &Kind::Asset)?,
                    animator: find(&ch.animator, &Kind::Component)?,
                    track: find(&ch.track, &Kind::Component)?,
                    phase_off: po,
                    phase_len: pl,
                    _pad: 0,
                });
            }

            let body = size_of::<SchemaHeader>()
                + (cdefs.len() + fdefs.len() + pdefs.len()) * 16
                + pcomps.len() * 8
                + strings.len()
                + defaults.len();
            let total = body.next_multiple_of(4) + ddefs.len() * size_of::<DomainDef>() + chdefs.len() * size_of::<ChannelDef>();
            let hdr = SchemaHeader {
                magic: SCHEMA_MAGIC,
                version: SCHEMA_VERSION,
                epoch: self.epoch,
                comp_count: cdefs.len() as u32,
                field_count: fdefs.len() as u32,
                pattern_count: pdefs.len() as u32,
                pattern_comp_count: pcomps.len() as u32,
                strings_len: strings.len() as u32,
                defaults_len: defaults.len() as u32,
                total_len: total as u32,
                domain_count: ddefs.len() as u32,
                channel_count: chdefs.len() as u32,
            };
            let mut out = Vec::with_capacity(total);
            fn push<T: Copy>(out: &mut Vec<u8>, v: &T) {
                out.extend_from_slice(unsafe { core::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) });
            }
            push(&mut out, &hdr);
            cdefs.iter().for_each(|d| push(&mut out, d));
            fdefs.iter().for_each(|d| push(&mut out, d));
            pdefs.iter().for_each(|d| push(&mut out, d));
            pcomps.iter().for_each(|d| push(&mut out, d));
            out.extend_from_slice(&strings);
            out.extend_from_slice(&defaults);
            out.resize(out.len().next_multiple_of(4), 0);
            ddefs.iter().for_each(|d| push(&mut out, d));
            chdefs.iter().for_each(|d| push(&mut out, d));
            debug_assert_eq!(out.len(), total);
            Ok(out)
        }
    }
}

#[cfg(feature = "std")]
pub use builder::{ChannelSpec, DomainSpec, FieldSpec, PatternSpec, SchemaBuilder};
