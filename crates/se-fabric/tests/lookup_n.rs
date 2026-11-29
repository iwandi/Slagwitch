//! M4f: LookupN (LKN) blocks: a variable-length list of elements per instance.
use se_fabric::{ArenaConfig, Fabric, FieldSpec, Format, Handle, PatternSpec, Scalar, SchemaBuilder};
use std::collections::BTreeMap;

fn fabric() -> Fabric {
    let schema = SchemaBuilder::new()
        .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1)])
        .component(
            "Buff",
            vec![FieldSpec::new("kind", Scalar::U16, 1).default_bytes(&7u16.to_le_bytes()), FieldSpec::new("t", Scalar::F64, 1)],
        )
        .pattern(PatternSpec::new("unit", &["Body", "Buff"]).lookup_n(&["Buff"]).extent_pages(4))
        .pattern(PatternSpec::new("tank", &["Body"]).optional(&["Buff"]).lookup_n(&["Buff"]).extent_pages(2))
        .build()
        .unwrap();
    Fabric::create(ArenaConfig { reserve_bytes: 1 << 30, ..Default::default() }, &schema).unwrap()
}

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

type Model = BTreeMap<u32, Vec<(u16, f64)>>;

fn check(f: &Fabric, model: &Model, all: &[u32]) {
    let (buff, kind, t) = (f.schema().find_component("Buff").unwrap(), f.field("Buff.kind").unwrap(), f.field("Buff.t").unwrap());
    for &id in all {
        match model.get(&id) {
            Some(list) => {
                assert_eq!(f.count(id, buff), Some(list.len() as u32), "id {id}");
                for (k, &(kd, tv)) in list.iter().enumerate() {
                    assert_eq!(f.read_at::<u16>(id, kind, k as u32), Some(kd), "id {id} kind {k}");
                    assert_eq!(f.read_at::<f64>(id, t, k as u32), Some(tv), "id {id} t {k}");
                }
                assert_eq!(f.get(id, t).map(|b| b.len()), Some(list.len() * 8));
            }
            None => assert_eq!(f.count(id, buff), None, "id {id}"),
        }
    }
    f.validate().unwrap();
}

#[test]
fn lists_push_remove_clear_and_survive_compaction() {
    let mut f = fabric();
    let mut all = spawn(&mut f, "unit", 900);
    all.extend(spawn(&mut f, "tank", 600));
    let unit = f.schema().find_pattern("unit").unwrap();
    let (buff, t) = (f.schema().find_component("Buff").unwrap(), f.field("Buff.t").unwrap());
    let kind = f.field("Buff.kind").unwrap();
    let mut model: Model = all.iter().filter(|&&id| f.pattern_of(id) == unit).map(|&id| (id, Vec::new())).collect();
    let mut rng = 0x9E37_79B9u32;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };
    let mut blocks_seen = std::collections::BTreeSet::new();
    for step in 0..40_000u32 {
        let id = all[(next() % all.len() as u32) as usize];
        let h = f.handle(id);
        match next() % 10 {
            0..=4 => {
                // push (lists grow past their room and get moved, the pool gets compacted)
                let got = f.list_push(id, buff).unwrap();
                match model.get_mut(&id) {
                    Some(list) => {
                        let k = got.expect("list exists");
                        assert_eq!(k as usize, list.len());
                        let tv = step as f64 * 0.5;
                        assert!(f.write_at(id, t, k, tv));
                        list.push((7, tv));
                    }
                    None => assert_eq!(got, None),
                }
            }
            5 | 6 => {
                if let Some(list) = model.get_mut(&id).filter(|l| !l.is_empty()) {
                    let k = next() % list.len() as u32;
                    assert!(f.list_remove(id, buff, k));
                    list.remove(k as usize);
                } else {
                    assert!(!f.list_remove(id, buff, 0));
                }
            }
            7 => {
                if let Some(list) = model.get_mut(&id).filter(|l| !l.is_empty()) {
                    let k = next() % list.len() as u32;
                    let kd = (next() % 100) as u16;
                    assert!(f.write_at(id, kind, k, kd));
                    list[k as usize].0 = kd;
                }
            }
            8 => {
                if step % 5 == 0 && f.list_clear(id, buff) {
                    model.get_mut(&id).unwrap().clear();
                }
            }
            _ => {
                // tanks gain and lose the whole list; units are despawned and respawned
                if f.pattern_of(id) == unit {
                    if step % 7 == 0 {
                        f.despawn(h).unwrap();
                        model.remove(&id);
                        let n = spawn(&mut f, "unit", 1)[0];
                        model.insert(n, Vec::new());
                        if !all.contains(&n) {
                            all.push(n);
                        }
                    }
                } else {
                    match model.entry(id) {
                        std::collections::btree_map::Entry::Occupied(e) => {
                            assert!(f.remove_component(h, buff).unwrap());
                            e.remove();
                        }
                        std::collections::btree_map::Entry::Vacant(e) => {
                            assert!(f.add_component(h, buff).unwrap());
                            e.insert(Vec::new());
                        }
                    }
                }
            }
        }
        if step % 4_000 == 0 {
            f.for_each_block(buff, |v| {
                assert_eq!(v.format, Format::Lkn);
                blocks_seen.insert(v.block);
            });
            check(&f, &model, &all);
        }
    }
    check(&f, &model, &all);
    assert!(blocks_seen.len() > 4, "blocks were rebuilt as lists grew: {}", blocks_seen.len());
    let longest = model.values().map(Vec::len).max().unwrap();
    assert!(longest > 8, "some lists outgrew several capacities: {longest}");
    let snap = f.snapshot_vec();
    check(&Fabric::restore(&snap).unwrap(), &model, &all);
}

#[test]
fn list_edges() {
    let mut f = fabric();
    let ids = spawn(&mut f, "unit", 3);
    let (buff, kind) = (f.schema().find_component("Buff").unwrap(), f.field("Buff.kind").unwrap());
    assert_eq!(f.count(ids[0], buff), Some(0), "spawned with an empty list");
    assert_eq!(f.get(ids[0], kind), Some(&[][..]));
    assert_eq!(f.list_push(ids[0], buff).unwrap(), Some(0));
    assert_eq!(f.read_at::<u16>(ids[0], kind, 0), Some(7), "pushed elements take the defaults");
    assert_eq!(f.read_at::<u16>(ids[0], kind, 1), None);
    assert!(!f.write_at(ids[0], kind, 1, 3u16));
    assert!(!f.list_remove(ids[0], buff, 1));
    assert!(f.list_clear(ids[0], buff));
    assert_eq!(f.count(ids[0], buff), Some(0));
    let tank = spawn(&mut f, "tank", 1)[0];
    assert_eq!(f.list_push(tank, buff).unwrap(), None, "tank has no list until added");
    let body = f.schema().find_component("Body").unwrap();
    assert_eq!(f.list_push(ids[1], body).unwrap(), None, "not a LookupN component");
    assert!(!f.is_alive(Handle::NULL));
    let both = SchemaBuilder::new()
        .component("B", vec![FieldSpec::new("x", Scalar::F32, 1)])
        .pattern(PatternSpec::new("p", &["B"]).lookup_n(&["B"]).lookup1(&["B"]))
        .build()
        .unwrap_err();
    assert!(both.contains("more than one storage format"), "{both}");
}
