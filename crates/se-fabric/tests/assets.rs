//! A0 (spec 09 §4.4): asset blobs stored in the fabric. Small blobs share slabs, large ones get a
//! block of their own; replacing blobs frees or compacts their old space; snapshots and both
//! reload paths (copying migration, in place) carry the blobs.
use se_fabric::{ArenaConfig, Fabric, FabricError, FieldMap, FieldSpec, MigrationPlan, PatternSpec, Scalar, SchemaBuilder};

fn cfg() -> ArenaConfig {
    ArenaConfig { reserve_bytes: 1 << 30, ..Default::default() }
}

/// Points (12 bytes) and a mesh vertex (pos + normal + u16 flag: stride 28), and a component that
/// changes between the schemas (`extra`).
fn schema(extra: bool) -> Vec<u8> {
    let mut b = SchemaBuilder::new()
        .component("Thing", vec![FieldSpec::new("v", Scalar::F32, 1)])
        .asset("Point", vec![FieldSpec::new("p", Scalar::F32, 3)])
        .asset(
            "Vertex",
            vec![FieldSpec::new("pos", Scalar::F32, 3), FieldSpec::new("normal", Scalar::F32, 3), FieldSpec::new("flag", Scalar::U16, 1)],
        );
    if extra {
        b = b.component("Extra", vec![FieldSpec::new("x", Scalar::U32, 1)]);
    }
    b.pattern(PatternSpec::new("thing", &["Thing"])).build().unwrap()
}

fn points(n: usize, k: f32) -> Vec<u8> {
    (0..n).flat_map(|i| [i as f32, k, -(i as f32)]).flat_map(f32::to_le_bytes).collect()
}

#[test]
fn blobs_pack_into_slabs_and_large_ones_get_blocks() {
    let mut f = Fabric::create(cfg(), &schema(false)).unwrap();
    let (pt, vx) = (f.schema().find_component("Point").unwrap(), f.schema().find_component("Vertex").unwrap());
    let thing = f.schema().find_component("Thing").unwrap();
    assert_eq!((f.asset_stride(pt), f.asset_stride(vx)), (12, 28), "C layout: the u16 pads to 4-byte alignment");
    assert_eq!((f.asset_count(pt), f.asset_index(pt)), (0, 0));
    assert_eq!(f.add_asset(thing, &[0; 4]), Err(FabricError::NotAsset));
    assert_eq!(f.add_asset(pt, &[0; 13]), Err(FabricError::AssetSize));
    // 300 small blobs (they span several 64 KiB slabs), one of 100k points (1.2 MB, its own block)
    let small: Vec<u32> = (0..300).map(|k| f.add_asset(pt, &points(20 + k % 7, k as f32)).unwrap()).collect();
    let big = f.add_asset(pt, &points(100_000, 0.5)).unwrap();
    let empty = f.add_asset(pt, &[]).unwrap();
    assert_eq!(small, (0..300).collect::<Vec<u32>>());
    assert_eq!((big, empty, f.asset_count(pt)), (300, 301, 302));
    for &k in &small {
        assert_eq!(f.asset(pt, k).unwrap(), &points(20 + k as usize % 7, k as f32)[..]);
    }
    assert_eq!(f.asset(pt, big).unwrap().len(), 1_200_000);
    assert_eq!(f.asset(pt, empty).unwrap().len(), 0);
    assert!(f.asset(pt, 302).is_none() && f.asset(vx, 0).is_none());
    f.validate().unwrap();
    // the epoch of the asset type moves with uploads (jobs rebind Asset<T>)
    let e = f.stream_epoch(pt);
    f.add_asset(pt, &points(1, 0.0)).unwrap();
    assert_ne!(f.stream_epoch(pt), e);
    assert!(f.asset_index(pt) != 0);
}

#[test]
fn replaced_blobs_free_their_space_and_slabs_compact() {
    let mut f = Fabric::create(cfg(), &schema(false)).unwrap();
    let pt = f.schema().find_component("Point").unwrap();
    let ids: Vec<u32> = (0..100).map(|k| f.add_asset(pt, &points(100, k as f32)).unwrap()).collect();
    let big = f.add_asset(pt, &points(50_000, 1.0)).unwrap();
    let blocks = f.validate().unwrap().blocks_allocated;
    // a large blob replaced by another large blob: the old block is freed
    f.set_asset(pt, big, &points(60_000, 2.0)).unwrap();
    assert_eq!(f.validate().unwrap().blocks_allocated, blocks);
    assert_eq!(f.asset(pt, big).unwrap(), &points(60_000, 2.0)[..]);
    // replacing every small blob many times: dead slab space is compacted, nothing grows unbounded
    for round in 0..20 {
        for &k in &ids {
            f.set_asset(pt, k, &points(100, (round * 1000 + k) as f32)).unwrap();
        }
    }
    for &k in &ids {
        assert_eq!(f.asset(pt, k).unwrap(), &points(100, (19 * 1000 + k) as f32)[..]);
    }
    let st = f.validate().unwrap();
    assert!(st.blocks_allocated <= blocks + 2, "slabs compacted: {} blocks, {} before", st.blocks_allocated, blocks);
    assert_eq!(f.set_asset(pt, 500, &[]), Err(FabricError::NoSuchAsset));
}

#[test]
fn snapshots_and_reloads_carry_assets() {
    let mut f = Fabric::create(cfg(), &schema(false)).unwrap();
    let (pt, vx) = (f.schema().find_component("Point").unwrap(), f.schema().find_component("Vertex").unwrap());
    let p: Vec<u32> = (0..10).map(|k| f.add_asset(pt, &points(30 + k, k as f32)).unwrap()).collect();
    let vbytes: Vec<u8> = (0..28 * 4000).map(|i| (i % 251) as u8).collect();
    let v = f.add_asset(vx, &vbytes).unwrap();
    let check = |f: &Fabric, pt: u32, vx: u32| {
        for (k, &id) in p.iter().enumerate() {
            assert_eq!(f.asset(pt, id).unwrap(), &points(30 + k, k as f32)[..]);
        }
        assert_eq!(f.asset(vx, v).unwrap(), &vbytes[..]);
    };
    // snapshot round trip
    let mut image = Vec::new();
    f.write_snapshot(|b| image.extend_from_slice(b));
    let r = Fabric::restore(&image).unwrap();
    check(&r, pt, vx);
    // reloads to a schema with one more component (ids shift): same names and layouts keep blobs
    let ns = schema(true);
    let n = Fabric::create(cfg(), &ns).unwrap();
    let plan = MigrationPlan {
        components: (0..n.schema().component_count()).map(|c| f.schema().find_component(n.schema().component_name(c))).collect(),
        fields: (0..n.schema().component_count()).map(|c| (0..n.schema().component(c).field_count).map(FieldMap::Copy).collect()).collect(),
        patterns: (0..n.schema().pattern_count() as u16).map(|p| f.schema().find_pattern(n.schema().pattern_name(p))).collect(),
    };
    let (npt, nvx) = (n.schema().find_component("Point").unwrap(), n.schema().find_component("Vertex").unwrap());
    let copied = f.migrate(cfg(), &ns, &plan).unwrap();
    check(&copied, npt, nvx);
    copied.validate().unwrap();
    let mut inplace = Fabric::restore(&image).unwrap();
    inplace.reload_in_place(&ns, &plan).unwrap();
    check(&inplace, npt, nvx);
    inplace.validate().unwrap();
    // an asset type that is dropped frees its blocks
    let before = inplace.validate().unwrap().blocks_allocated;
    let drop_vx = SchemaBuilder::new()
        .component("Thing", vec![FieldSpec::new("v", Scalar::F32, 1)])
        .asset("Point", vec![FieldSpec::new("p", Scalar::F32, 3)])
        .component("Extra", vec![FieldSpec::new("x", Scalar::U32, 1)])
        .pattern(PatternSpec::new("thing", &["Thing"]))
        .build()
        .unwrap();
    let d = Fabric::create(cfg(), &drop_vx).unwrap();
    let plan = MigrationPlan {
        components: (0..d.schema().component_count()).map(|c| inplace.schema().find_component(d.schema().component_name(c))).collect(),
        fields: (0..d.schema().component_count()).map(|c| (0..d.schema().component(c).field_count).map(FieldMap::Copy).collect()).collect(),
        patterns: (0..d.schema().pattern_count() as u16).map(|p| inplace.schema().find_pattern(d.schema().pattern_name(p))).collect(),
    };
    inplace.reload_in_place(&drop_vx, &plan).unwrap();
    let after = inplace.validate().unwrap().blocks_allocated;
    assert!(after < before, "the Vertex store's blocks were freed: {before} -> {after}");
    let dpt = inplace.schema().find_component("Point").unwrap();
    assert_eq!(inplace.asset(dpt, p[3]).unwrap(), &points(33, 3.0)[..]);
}
