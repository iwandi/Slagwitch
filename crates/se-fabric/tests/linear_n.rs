//! M4e: LinearN (LFN) blocks: `repeat` elements per instance, optional `used` count.
use se_fabric::{ArenaConfig, Fabric, FieldSpec, Format, PatternSpec, Scalar, SchemaBuilder};
use std::collections::BTreeMap;

fn fabric() -> Fabric {
    let schema = SchemaBuilder::new()
        .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1).default_f32(&[2.0])])
        .component("Wheels", vec![FieldSpec::new("angle", Scalar::F32, 1).default_f32(&[1.5]), FieldSpec::new("grip", Scalar::F32, 2)])
        .component("Inventory", vec![FieldSpec::new("item", Scalar::U32, 1), FieldSpec::new("qty", Scalar::U16, 1)])
        .pattern(PatternSpec::new("car", &["Body", "Wheels"]).linear_n("Wheels", 4, false).extent_pages(4))
        .pattern(PatternSpec::new("truck", &["Body", "Wheels"]).linear_n("Wheels", 6, false).extent_pages(4))
        .pattern(PatternSpec::new("bag", &["Body"]).optional(&["Inventory"]).linear_n("Inventory", 8, true).extent_pages(4))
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

#[test]
fn linear_n_defaults_elements_and_counts() {
    let mut f = fabric();
    let cars = spawn(&mut f, "car", 300);
    let trucks = spawn(&mut f, "truck", 300);
    let (angle, grip, wheels) =
        (f.field("Wheels.angle").unwrap(), f.field("Wheels.grip").unwrap(), f.schema().find_component("Wheels").unwrap());
    // every element starts at the default; the whole value reads as an array
    assert_eq!(f.read::<[f32; 4]>(cars[7], angle), Some([1.5; 4]));
    assert_eq!(f.read::<[f32; 6]>(trucks[7], angle), Some([1.5; 6]));
    assert_eq!(f.read::<[[f32; 2]; 4]>(cars[0], grip), Some([[0.0; 2]; 4]));
    assert_eq!((f.repeat_of(cars[0], wheels), f.count(trucks[0], wheels)), (Some(4), Some(6)));
    // element access stays inside the instance
    assert!(f.write_at(cars[7], angle, 3, 9.0f32));
    assert!(!f.write_at(cars[7], angle, 4, 9.0f32));
    assert_eq!(f.read_at::<f32>(cars[7], angle, 3), Some(9.0));
    assert_eq!(f.read_at::<f32>(cars[8], angle, 3), Some(1.5), "neighbour untouched");
    assert_eq!(f.read_at::<f32>(cars[7], angle, 4), None);
    // blocks are LinearN with the repeat
    let mut formats = Vec::new();
    f.for_each_block(wheels, |v| formats.push((v.format, v.repeat)));
    assert!(formats.contains(&(Format::Lfn, 4)) && formats.contains(&(Format::Lfn, 6)), "{formats:?}");
    f.validate().unwrap();
}

#[test]
fn counted_linear_n_tracks_used_and_survives_snapshots() {
    let mut f = fabric();
    let bags = spawn(&mut f, "bag", 700);
    let inv = f.schema().find_component("Inventory").unwrap();
    let (item, qty) = (f.field("Inventory.item").unwrap(), f.field("Inventory.qty").unwrap());
    // model: id -> (used, items, qtys)
    let mut model: BTreeMap<u32, (u32, [u32; 8], [u16; 8])> = BTreeMap::new();
    let mut rng = 0x1234_5678u32;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };
    for _ in 0..6_000 {
        let id = bags[(next() % bags.len() as u32) as usize];
        let h = f.handle(id);
        match next() % 4 {
            0 => {
                if f.add_component(h, inv).unwrap() {
                    model.insert(id, (0, [0; 8], [0; 8]));
                }
            }
            1 => {
                if f.remove_component(h, inv).unwrap() {
                    model.remove(&id);
                }
            }
            _ => {
                if let Some(m) = model.get_mut(&id) {
                    let k = next() % 8;
                    let (it, q) = (next(), (next() % 1000) as u16);
                    assert!(f.write_at(id, item, k, it) && f.write_at(id, qty, k, q));
                    m.1[k as usize] = it;
                    m.2[k as usize] = q;
                    let n = next() % 12; // clamped to the repeat
                    assert!(f.set_count(id, inv, n));
                    m.0 = n.min(8);
                } else {
                    assert!(!f.set_count(id, inv, 1));
                }
            }
        }
    }
    let check = |f: &Fabric| {
        for &id in &bags {
            match model.get(&id) {
                Some(m) => {
                    assert_eq!(f.count(id, inv), Some(m.0), "id {id}");
                    assert_eq!(f.read::<[u32; 8]>(id, item), Some(m.1));
                    assert_eq!(f.read::<[u16; 8]>(id, qty), Some(m.2));
                }
                None => assert_eq!(f.count(id, inv), None),
            }
        }
        f.validate().unwrap();
    };
    check(&f);
    let snap = f.snapshot_vec();
    check(&Fabric::restore(&snap).unwrap());
    // a re-added component starts empty
    let id = *model.keys().next().unwrap();
    f.remove_component(f.handle(id), inv).unwrap();
    f.add_component(f.handle(id), inv).unwrap();
    assert_eq!((f.count(id, inv), f.read::<[u32; 8]>(id, item)), (Some(0), Some([0; 8])));
}

#[test]
fn bad_linear_n_definitions_are_rejected() {
    let base = || SchemaBuilder::new().component("W", vec![FieldSpec::new("a", Scalar::F32, 1)]);
    let zero = base().pattern(PatternSpec::new("p", &["W"]).linear_n("W", 0, false)).build().unwrap_err();
    assert!(zero.contains("repeat must be 1..=4096"), "{zero}");
    let both = base().pattern(PatternSpec::new("p", &["W"]).linear_n("W", 4, false).lookup1(&["W"])).build().unwrap_err();
    assert!(both.contains("both Lookup1 and LinearN"), "{both}");
    let foreign = base().pattern(PatternSpec::new("p", &[]).linear_n("W", 4, false)).build().unwrap_err();
    assert!(foreign.contains("is not one of its components"), "{foreign}");
}
