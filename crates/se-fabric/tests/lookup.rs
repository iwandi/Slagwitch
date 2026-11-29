//! M4a: Lookup1 blocks (spec 01 §5.3) and optional components, checked against a
//! `BTreeMap` reference under random add/remove/spawn/despawn.
mod common;
use common::{Rng, small_arena};
use se_fabric::{Fabric, FabricError, FieldSpec, Format, PageLoc, PatternSpec, Scalar, SchemaBuilder};
use std::collections::BTreeMap;

/// Reference state per instance: (hp, OnFire (burn, ticks), Stunned t).
type Model = (f32, Option<(f32, u32)>, Option<f32>);

/// unit: Transform (LF1), Health (Lookup1, required), OnFire (Lookup1, optional),
/// Stunned (LF1, optional). Extents of 4 pages (1024 ids).
fn mixed() -> Fabric {
    let s = SchemaBuilder::new()
        .epoch(1)
        .component("Transform", vec![FieldSpec::new("pos", Scalar::F32, 3)])
        .component("Health", vec![FieldSpec::new("hp", Scalar::F32, 1).default_f32(&[100.0])])
        .component("OnFire", vec![FieldSpec::new("burn", Scalar::F32, 1).default_f32(&[2.5]), FieldSpec::new("ticks", Scalar::U32, 1)])
        .component("Stunned", vec![FieldSpec::new("t", Scalar::F32, 1).default_f32(&[1.0])])
        .pattern(
            PatternSpec::new("unit", &["Transform", "Health"])
                .optional(&["OnFire", "Stunned"])
                .lookup1(&["Health", "OnFire"])
                .extent_pages(4),
        )
        .build()
        .expect("schema");
    Fabric::create(small_arena(), &s).expect("fabric")
}

fn comp(f: &Fabric, n: &str) -> u32 {
    f.schema().find_component(n).unwrap()
}

#[test]
fn lookup_required_component_reads_defaults_and_writes() {
    let mut f = mixed();
    let p = f.schema().find_pattern("unit").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 3000, |r| ids.extend(r)).unwrap();
    let (health, hp) = (comp(&f, "Health"), f.field("Health.hp").unwrap());
    assert_eq!(f.live(health), 3000);
    for &id in &ids {
        assert!(f.has(id, health));
        assert_eq!(f.read::<f32>(id, hp), Some(100.0));
        assert!(f.write(id, hp, id as f32));
    }
    for &id in &ids {
        assert_eq!(f.read::<f32>(id, hp), Some(id as f32));
    }
    // one Lookup1 block per extent (3000 ids -> 3 extents of 1024)
    let mut blocks = 0;
    f.for_each_block(health, |b| {
        assert_eq!(b.format, Format::Lk1);
        assert!(b.keys().windows(2).all(|w| w[0] < w[1]));
        blocks += 1;
    });
    assert_eq!(blocks, 3);
    match f.page_loc(health, 0) {
        Some(PageLoc::Lookup { block }) => assert!(f.block_capacity(block) >= 1024),
        other => panic!("expected lookup page, got {other:?}"),
    }
    assert!(matches!(f.page_loc(comp(&f, "Transform"), 0), Some(PageLoc::Linear { .. })));
    f.validate().unwrap();
}

#[test]
fn optional_components_add_remove() {
    let mut f = mixed();
    let p = f.schema().find_pattern("unit").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 100, |r| ids.extend(r)).unwrap();
    let (fire, stun, tr) = (comp(&f, "OnFire"), comp(&f, "Stunned"), comp(&f, "Transform"));
    let (burn, t) = (f.field("OnFire.burn").unwrap(), f.field("Stunned.t").unwrap());
    assert!(!f.has(5, fire) && !f.has(5, stun), "optional components start absent");
    let h = f.handle(5);
    let e0 = f.struct_epoch();
    assert!(f.add_component(h, fire).unwrap());
    assert!(f.struct_epoch() != e0);
    assert!(!f.add_component(h, fire).unwrap(), "already present");
    assert!(f.add_component(h, stun).unwrap());
    assert_eq!(f.read::<f32>(5, burn), Some(2.5));
    assert_eq!(f.read::<f32>(5, t), Some(1.0));
    assert!(f.read::<f32>(6, burn).is_none());
    assert!(matches!(f.add_component(h, tr), Err(FabricError::NotOptional)));
    f.validate().unwrap();

    assert!(f.remove_component(h, fire).unwrap());
    assert!(!f.remove_component(h, fire).unwrap());
    assert_eq!(f.live(fire), 0);
    assert!(f.page_loc(fire, 0).is_none(), "empty lookup block freed and unmapped");
    // despawn removes present optional components too
    assert!(f.despawn(h).unwrap());
    assert_eq!(f.live(stun), 0);
    assert!(!f.add_component(h, stun).unwrap(), "stale handle");
    f.validate().unwrap();
}

#[test]
fn lookup_growth_and_random_ops_match_reference() {
    let mut f = mixed();
    let p = f.schema().find_pattern("unit").unwrap();
    let (fire, stun, health) = (comp(&f, "OnFire"), comp(&f, "Stunned"), comp(&f, "Health"));
    let (burn, ticks, t, hp) =
        (f.field("OnFire.burn").unwrap(), f.field("OnFire.ticks").unwrap(), f.field("Stunned.t").unwrap(), f.field("Health.hp").unwrap());
    // reference: id -> (hp, Option<(burn, ticks)>, Option<t>)
    let mut model: BTreeMap<u32, Model> = BTreeMap::new();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let mut ids = Vec::new();
    f.spawn(p, 4000, |r| ids.extend(r)).unwrap();
    for &id in &ids {
        model.insert(id, (100.0, None, None));
    }
    for step in 0..20_000u32 {
        let live: Vec<u32> = if step % 512 == 0 { model.keys().copied().collect() } else { Vec::new() };
        let pick = |rng: &mut Rng| -> Option<u32> {
            if model.is_empty() {
                return None;
            }
            let k = rng.below(model.len() as u64) as usize;
            model.keys().nth(k).copied()
        };
        match rng.below(10) {
            0..=2 => {
                if let Some(id) = pick(&mut rng) {
                    let added = f.add_component(f.handle(id), fire).unwrap();
                    let e = model.get_mut(&id).unwrap();
                    assert_eq!(added, e.1.is_none());
                    if added {
                        e.1 = Some((2.5, 0));
                    }
                    let v = step as f32;
                    assert!(f.write(id, ticks, step));
                    assert!(f.write(id, burn, v));
                    e.1 = Some((v, step));
                }
            }
            3 => {
                if let Some(id) = pick(&mut rng) {
                    let removed = f.remove_component(f.handle(id), fire).unwrap();
                    let e = model.get_mut(&id).unwrap();
                    assert_eq!(removed, e.1.is_some());
                    e.1 = None;
                }
            }
            4 => {
                if let Some(id) = pick(&mut rng) {
                    let h = f.handle(id);
                    let e = model.get_mut(&id).unwrap();
                    if e.2.is_some() {
                        assert!(f.remove_component(h, stun).unwrap());
                        e.2 = None;
                    } else {
                        assert!(f.add_component(h, stun).unwrap());
                        e.2 = Some(1.0);
                    }
                }
            }
            5 => {
                if let Some(id) = pick(&mut rng) {
                    assert!(f.write(id, hp, -(step as f32)));
                    model.get_mut(&id).unwrap().0 = -(step as f32);
                }
            }
            6 => {
                if let Some(id) = pick(&mut rng) {
                    assert!(f.despawn(f.handle(id)).unwrap());
                    model.remove(&id);
                }
            }
            _ => {
                let n = 1 + rng.below(40) as u32;
                f.spawn(p, n, |r| {
                    for id in r {
                        assert!(model.insert(id, (100.0, None, None)).is_none());
                    }
                })
                .unwrap();
            }
        }
        if !live.is_empty() {
            f.validate().unwrap();
        }
    }
    f.validate().unwrap();
    assert_eq!(f.live(health), model.len() as u32);
    assert_eq!(f.live(fire), model.values().filter(|e| e.1.is_some()).count() as u32);
    assert_eq!(f.live(stun), model.values().filter(|e| e.2.is_some()).count() as u32);
    for (&id, e) in &model {
        assert_eq!(f.read::<f32>(id, hp), Some(e.0), "hp of {id}");
        assert_eq!(f.read::<f32>(id, burn), e.1.map(|x| x.0), "burn of {id}");
        assert_eq!(f.read::<u32>(id, ticks), e.1.map(|x| x.1), "ticks of {id}");
        assert_eq!(f.read::<f32>(id, t), e.2, "t of {id}");
    }
    // lookup keys enumerate exactly the ids with OnFire
    let mut keys = Vec::new();
    f.for_each_block(fire, |b| keys.extend_from_slice(b.keys()));
    let want: Vec<u32> = model.iter().filter(|e| e.1.1.is_some()).map(|e| *e.0).collect();
    assert_eq!(keys, want);

    // snapshot round trip keeps lookup blocks intact
    let img = f.snapshot_vec();
    let g = Fabric::restore(&img).unwrap();
    g.validate().unwrap();
    for (&id, e) in &model {
        assert_eq!(g.read::<f32>(id, burn), e.1.map(|x| x.0));
        assert_eq!(g.read::<f32>(id, hp), Some(e.0));
    }
}

#[test]
fn lookup_block_grows_to_full_extent() {
    let mut f = mixed();
    let p = f.schema().find_pattern("unit").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 1024, |r| ids.extend(r)).unwrap();
    let fire = comp(&f, "OnFire");
    let ticks = f.field("OnFire.ticks").unwrap();
    // add in reverse order: every insert is at the front, blocks grow 64 -> 128 -> ... -> 1024
    let mut caps = Vec::new();
    for &id in ids.iter().rev() {
        assert!(f.add_component(f.handle(id), fire).unwrap());
        f.write(id, ticks, id * 3);
        if let Some(PageLoc::Lookup { block }) = f.page_loc(fire, 0) {
            let c = f.block_capacity(block);
            if caps.last() != Some(&c) {
                caps.push(c);
            }
        }
    }
    assert!(caps.len() >= 3, "lookup block grew: {caps:?}");
    for &id in &ids {
        assert_eq!(f.read::<u32>(id, ticks), Some(id * 3));
    }
    f.validate().unwrap();
}
