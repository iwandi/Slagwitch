//! Fabric M1: schema, id pools, spawn/despawn, generations, LF1 blocks, page tables, access,
//! iteration and invariants (spec 01 §10).
mod common;
use common::{Rng, fabric, spawn};
use se_fabric::{CORE_GENERATION, CORE_PATTERN, Fabric, FabricError, FieldSpec, Handle, PATTERN_NONE, Scalar, SchemaBuilder};

fn comp(f: &Fabric, name: &str) -> u32 {
    f.schema().find_component(name).unwrap()
}

#[test]
fn schema_has_core_streams_and_none_pattern() {
    let f = fabric();
    let s = f.schema();
    assert_eq!(s.component_name(CORE_GENERATION), "core.generation");
    assert_eq!(s.component_name(CORE_PATTERN), "core.pattern");
    assert_eq!(s.pattern_name(PATTERN_NONE), "none");
    assert_eq!(s.find_field("Transform.rot"), Some((comp(&f, "Transform"), 1)));
    assert!(s.find_field("Transform.nope").is_none());
    f.validate().unwrap();
}

#[test]
fn schema_builder_rejects_bad_input() {
    let dup = SchemaBuilder::new().component("A", vec![]).component("A", vec![]).build();
    assert!(dup.is_err());
    let bad_default = SchemaBuilder::new().component("A", vec![FieldSpec::new("x", Scalar::F32, 3).default_f32(&[1.0])]).build();
    assert!(bad_default.is_err());
    let unknown = SchemaBuilder::new().pattern(se_fabric::PatternSpec::new("p", &["Missing"])).build();
    assert!(unknown.is_err());
}

#[test]
fn spawn_is_contiguous_per_pattern_with_defaults() {
    let mut f = fabric();
    let units = spawn(&mut f, "unit", 10_000);
    assert_eq!(units, (0..10_000).collect::<Vec<_>>(), "units get contiguous ids from 0");
    let bullets = spawn(&mut f, "bullet", 3_000);
    // unit extents are 16 pages (4096 ids); 3 extents used -> bullets start at page 48
    assert_eq!(bullets, (12_288..15_288).collect::<Vec<_>>(), "bullets contiguous in their own extents");

    let (hp, rot, pos) = (f.field("Health.hp").unwrap(), f.field("Transform.rot").unwrap(), f.field("Transform.pos").unwrap());
    let unit = f.schema().find_pattern("unit").unwrap();
    for &id in units.iter().step_by(97) {
        assert_eq!(f.pattern_of(id), unit);
        assert_eq!(f.read::<f32>(id, hp), Some(100.0));
        assert_eq!(f.read::<[f32; 4]>(id, rot), Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(f.read::<[f32; 3]>(id, pos), Some([0.0; 3]));
        assert!(f.has(id, comp(&f, "Alive")));
    }
    for &id in bullets.iter().step_by(31) {
        assert!(f.read::<f32>(id, hp).is_none(), "bullets have no Health");
        assert!(!f.has(id, comp(&f, "Alive")));
        assert_eq!(f.read::<[f32; 4]>(id, rot), Some([0.0, 0.0, 0.0, 1.0]));
    }
    assert_eq!(f.live(comp(&f, "Transform")), 13_000);
    assert_eq!(f.live(comp(&f, "Health")), 10_000);
    let st = f.validate().unwrap();
    assert_eq!(st.live_instances, 13_000);
}

#[test]
fn write_read_roundtrip_and_iteration() {
    let mut f = fabric();
    let ids = spawn(&mut f, "unit", 5_000);
    let pos = f.field("Transform.pos").unwrap();
    for &id in &ids {
        assert!(f.write(id, pos, [id as f32, 2.0 * id as f32, -1.0f32]));
    }
    for &id in &ids {
        assert_eq!(f.read::<[f32; 3]>(id, pos), Some([id as f32, 2.0 * id as f32, -1.0]));
    }
    // iteration: every present slot of every block, column bytes = written values
    let t = comp(&f, "Transform");
    let (mut seen, mut blocks) = (0u32, 0u32);
    f.for_each_block(t, |b| {
        blocks += 1;
        let col = b.column(pos.index);
        for slot in 0..b.capacity {
            if b.present(slot) {
                let id = b.inst_start + slot;
                let v: [f32; 3] = unsafe { core::ptr::read_unaligned(col.as_ptr().add(slot as usize * 12) as *const [f32; 3]) };
                assert_eq!(v, [id as f32, 2.0 * id as f32, -1.0]);
                seen += 1;
            }
        }
    });
    assert_eq!(seen, 5_000);
    assert!(blocks >= 2, "5000 Transform rows need several blocks");
    f.validate().unwrap();
}

#[test]
fn despawn_generations_and_lowest_reuse() {
    let mut f = fabric();
    let ids = spawn(&mut f, "unit", 1_000);
    let h5 = f.handle(5);
    assert!(f.is_alive(h5));
    for id in [5u32, 6, 100] {
        assert!(f.despawn(f.handle(id)).unwrap());
    }
    assert!(!f.is_alive(h5), "stale handle detected");
    assert!(!f.despawn(h5).unwrap(), "double despawn is rejected");
    assert_eq!(f.pattern_of(5), PATTERN_NONE);
    assert!(f.read::<f32>(5, f.field("Health.hp").unwrap()).is_none());
    f.validate().unwrap();

    let again = spawn(&mut f, "unit", 3);
    assert_eq!(again, vec![5, 6, 100], "lowest free ids are reused first");
    assert_eq!(f.handle(5).generation(), h5.generation() + 1, "generation bumped");
    assert_eq!(f.read::<f32>(5, f.field("Health.hp").unwrap()), Some(100.0), "defaults re-applied");
    let next = spawn(&mut f, "unit", 2);
    assert_eq!(next, vec![1_000, 1_001]);
    let _ = ids;
    f.validate().unwrap();
}

#[test]
fn empty_blocks_are_freed_and_memory_merges() {
    let mut f = fabric();
    let baseline = f.validate().unwrap();
    let ids = spawn(&mut f, "bullet", 4_096);
    let loaded = f.validate().unwrap();
    assert!(loaded.data_blocks > baseline.data_blocks);
    for &id in &ids {
        assert!(f.despawn(f.handle(id)).unwrap());
    }
    let st = f.validate().unwrap();
    let (t, v) = (comp(&f, "Transform"), comp(&f, "Velocity"));
    let mut n = 0;
    f.for_each_block(t, |_| n += 1);
    f.for_each_block(v, |_| n += 1);
    assert_eq!(n, 0, "all Transform/Velocity blocks of despawned bullets were freed");
    // only core-stream data blocks (generation + pattern) remain
    assert_eq!(st.data_blocks, 2, "core.generation and core.pattern blocks persist");
    assert_eq!(st.live_instances, 0);
}

#[test]
fn random_churn_keeps_invariants() {
    let mut f = fabric();
    let mut rng = Rng(42);
    let mut alive: Vec<Handle> = Vec::new();
    let hp = f.field("Health.hp").unwrap();
    for round in 0..60 {
        let pattern = if rng.below(2) == 0 { "unit" } else { "bullet" };
        for id in spawn(&mut f, pattern, 1 + rng.below(700) as u32) {
            alive.push(f.handle(id));
            f.write(id, hp, id as f32); // no-op for bullets (no Health)
        }
        for _ in 0..rng.below(alive.len() as u64 / 2 + 1) {
            let i = rng.below(alive.len() as u64) as usize;
            let h = alive.swap_remove(i);
            assert!(f.despawn(h).unwrap());
        }
        if round % 10 == 0 {
            f.validate().unwrap();
        }
    }
    let st = f.validate().unwrap();
    assert_eq!(st.live_instances as usize, alive.len());
    for h in &alive {
        assert!(f.is_alive(*h));
        if let Some(v) = f.read::<f32>(h.id(), hp) {
            assert_eq!(v, h.id() as f32);
        }
    }
}

#[test]
fn bad_pattern_is_rejected() {
    let mut f = fabric();
    assert_eq!(f.spawn(PATTERN_NONE, 1, |_| {}), Err(FabricError::BadPattern));
    assert_eq!(f.spawn(99, 1, |_| {}), Err(FabricError::BadPattern));
}
