//! Gameplay tables the sync point applies (spec 10): templates (§5), pooled patterns (§6.2),
//! relations (§8) and scope singletons that cannot be despawned (§7). `se-game` builds them from
//! the project config and hands them to `Runtime::set_game`.
use se_fabric::{Fabric, FieldRef, Handle};

/// Named initial values for one pattern: `(field, byte offset into bytes)`, one element each.
#[derive(Clone, Debug, Default)]
pub struct Template {
    pub pattern: u16,
    pub writes: Vec<(FieldRef, u32)>,
    pub bytes: Vec<u8>,
}

impl Template {
    /// Writes the template's values into instance `id` (fields it lacks are skipped).
    pub fn apply(&self, f: &mut Fabric, id: u32) {
        for &(fr, off) in &self.writes {
            write_bytes(f, id, fr, &self.bytes[off as usize..off as usize + fr.size as usize]);
        }
    }
    /// Components the template writes (for change stamps).
    pub fn components(&self) -> impl Iterator<Item = u32> + '_ {
        self.writes.iter().map(|w| w.0.comp)
    }
    /// The template as `TemplateValue` / `PoolValue` rows (spec 14 P4): per field
    /// `comp << 16 | field`, its word count, 16 words of value; one empty row for no values.
    pub fn rows(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VALUE_ROW * self.writes.len().max(1));
        for &(fr, off) in &self.writes {
            let n = (fr.size as usize).div_ceil(4).min(16);
            out.extend(((fr.comp << 16) | fr.index as u32).to_ne_bytes());
            out.extend((n as u32).to_ne_bytes());
            let mut v = [0u8; 64];
            let b = &self.bytes[off as usize..off as usize + (fr.size as usize).min(64)];
            v[..b.len()].copy_from_slice(b);
            out.extend(v);
        }
        if out.is_empty() {
            out.resize(VALUE_ROW, 0);
        }
        out
    }
}

/// Bytes per `TemplateValue` / `PoolValue` row.
pub const VALUE_ROW: usize = 72;

/// Writes the `TemplateValue` rows of blob `t` of asset type `c` into instance `id` (spec 14
/// P4: templates are fabric data). False if the blob is missing.
pub fn apply_rows(f: &mut Fabric, c: u32, t: u32, id: u32) -> bool {
    let Some(n) = f.asset(c, t).map(|b| b.len() / VALUE_ROW) else { return false };
    for k in 0..n {
        let mut row = [0u8; VALUE_ROW];
        if let Some(b) = f.asset(c, t) {
            row.copy_from_slice(&b[k * VALUE_ROW..(k + 1) * VALUE_ROW]);
        }
        let field = u32::from_ne_bytes(row[0..4].try_into().unwrap());
        let words = u32::from_ne_bytes(row[4..8].try_into().unwrap()) as usize;
        if words == 0 {
            continue;
        }
        if let Some(fr) = field_ref(f, field) {
            write_bytes(f, id, fr, &row[8..8 + (fr.size as usize).min(words * 4)]);
        }
    }
    true
}

/// A pooled pattern (spec 10 §6.2): grows by `grow` instances when empty, never beyond `max`;
/// `inactive` holds the values written into a released instance (e.g. `Renderable.mesh` = none).
#[derive(Clone, Debug, Default)]
pub struct PoolSpec {
    pub grow: u32,
    pub max: u32,
    pub inactive: Template,
}

/// A declared relation (spec 10 §8.2): the child's `InstanceRef` field and the parent side, a
/// LookupN list of `InstanceRef` (1:n) or one `InstanceRef` (1:1); `cascade`: despawning a parent
/// despawns its children (else they are detached).
#[derive(Clone, Copy, Debug)]
pub struct Relation {
    pub child: FieldRef,
    pub parent_list: Option<FieldRef>,
    pub parent_one: Option<FieldRef>,
    pub cascade: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GameTables {
    pub templates: Vec<Template>,
    /// The `TemplateValue` asset type holding the templates as blobs (spec 14 P4), if uploaded:
    /// the runtime applies job spawns' templates from the fabric.
    pub template_values: Option<u32>,
    /// By pattern id.
    pub pools: Vec<Option<PoolSpec>>,
    pub relations: Vec<Relation>,
    /// By pattern id: despawns are ignored and counted (global and team scopes, §7.1).
    pub protected: Vec<bool>,
    /// The tag component pooled instances carry while inactive (jobs skip them through it).
    pub inactive: Option<u32>,
}

impl GameTables {
    pub fn pool(&self, p: u16) -> Option<&PoolSpec> {
        self.pools.get(p as usize).and_then(Option::as_ref)
    }
    pub fn is_protected(&self, p: u16) -> bool {
        self.protected.get(p as usize).copied().unwrap_or(false)
    }
}

/// Writes one element of `bytes` into field `fr` of `id` (every element of a LinearN field).
/// False if the instance lacks the field.
pub fn write_bytes(f: &mut Fabric, id: u32, fr: FieldRef, bytes: &[u8]) -> bool {
    let size = fr.size as usize;
    match f.get_mut(id, fr) {
        Some(dst) => {
            for e in dst.chunks_exact_mut(size) {
                e.copy_from_slice(&bytes[..size]);
            }
            true
        }
        None => false,
    }
}

/// The handle in an `InstanceRef` field (NULL if absent).
pub fn read_handle(f: &Fabric, id: u32, fr: FieldRef) -> Handle {
    f.get(id, fr).and_then(|b| b.get(..8)).map(|b| Handle(u64::from_ne_bytes(b.try_into().unwrap()))).unwrap_or(Handle::NULL)
}

/// The field named by a `FIELD_<C>_<f>` constant (`comp << 16 | field index`).
pub fn field_ref(f: &Fabric, id: u32) -> Option<FieldRef> {
    let (c, i) = (id >> 16, id & 0xFFFF);
    let s = f.schema();
    if c >= s.component_count() || i >= s.component(c).field_count as u32 {
        return None;
    }
    let fd = s.component_field(c, i);
    Some(FieldRef { comp: c, index: i as u16, size: fd.size, scalar: se_fabric::Scalar::from_u8(fd.scalar)?, lanes: fd.lanes })
}
