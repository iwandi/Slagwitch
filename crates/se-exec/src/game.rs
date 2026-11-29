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
