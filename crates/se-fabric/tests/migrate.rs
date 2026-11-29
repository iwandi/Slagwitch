//! M5a: `Fabric::migrate` builds a new fabric for a changed schema; ids, generations, holes,
//! optional components, fixed arrays and lists survive; fields are copied, cast or defaulted.
use se_fabric::{ArenaConfig, Fabric, FieldMap, FieldSpec, Handle, MigrationPlan, PatternSpec, Scalar, SchemaBuilder};

fn cfg() -> ArenaConfig {
    ArenaConfig { reserve_bytes: 1 << 30, ..Default::default() }
}

fn old_schema() -> Vec<u8> {
    SchemaBuilder::new()
        .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1), FieldSpec::new("pos", Scalar::F32, 2)])
        .component("Health", vec![FieldSpec::new("hp", Scalar::F32, 1)])
        .component("Wheels", vec![FieldSpec::new("angle", Scalar::F32, 1)])
        .component("Buff", vec![FieldSpec::new("t", Scalar::U16, 1)])
        .pattern(PatternSpec::new("unit", &["Body", "Health", "Wheels"]).linear_n("Wheels", 4, false).extent_pages(4))
        .pattern(PatternSpec::new("tank", &["Body"]).optional(&["Buff"]).lookup_n(&["Buff"]).extent_pages(2))
        .build()
        .unwrap()
}

/// Body.mass f32 -> f64 (cast), Body.pos f32x2 -> f32x3 (cast: third lane default), new field
/// Body.tag (default 9); Health removed; Armor added to unit; Wheels 4 -> 6 elements; Buff gains a
/// field; a new pattern "drone".
fn new_schema() -> Vec<u8> {
    SchemaBuilder::new()
        .component("Armor", vec![FieldSpec::new("value", Scalar::U32, 1).default_u32(&[3])])
        .component(
            "Body",
            vec![
                FieldSpec::new("mass", Scalar::F64, 1),
                FieldSpec::new("pos", Scalar::F32, 3).default_f32(&[0.0, 0.0, 7.0]),
                FieldSpec::new("tag", Scalar::U32, 1).default_u32(&[9]),
            ],
        )
        .component("Buff", vec![FieldSpec::new("t", Scalar::U16, 1), FieldSpec::new("power", Scalar::F32, 1).default_f32(&[1.5])])
        .component("Wheels", vec![FieldSpec::new("angle", Scalar::F32, 1).default_f32(&[0.5])])
        .pattern(PatternSpec::new("drone", &["Body"]).extent_pages(1))
        .pattern(PatternSpec::new("tank", &["Body"]).optional(&["Buff"]).lookup_n(&["Buff"]).extent_pages(2))
        .pattern(PatternSpec::new("unit", &["Body", "Armor", "Wheels"]).linear_n("Wheels", 6, false).extent_pages(4))
        .build()
        .unwrap()
}

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn plan(old: &Fabric, new: &Fabric) -> MigrationPlan {
    let (os, ns) = (old.schema(), new.schema());
    let mut plan = MigrationPlan::default();
    for c in 0..ns.component_count() {
        let from = os.find_component(ns.component_name(c));
        plan.components.push(from);
        let mut fields = Vec::new();
        for i in 0..ns.component(c).field_count as u32 {
            let nfd = ns.component_field(c, i);
            let name = ns.field_name(&nfd);
            let m = from
                .and_then(|oc| (0..os.component(oc).field_count as u32).find(|&j| os.field_name(&os.component_field(oc, j)) == name))
                .map(|j| {
                    let ofd = os.component_field(from.unwrap(), j);
                    if ofd.scalar == nfd.scalar && ofd.lanes == nfd.lanes { FieldMap::Copy(j as u16) } else { FieldMap::Cast(j as u16) }
                });
            fields.push(m.unwrap_or(FieldMap::Default));
        }
        plan.fields.push(fields);
    }
    plan.patterns = (0..ns.pattern_count() as u16).map(|p| if p == 0 { Some(0) } else { os.find_pattern(ns.pattern_name(p)) }).collect();
    plan
}

#[test]
fn migration_keeps_ids_generations_and_converts_data() {
    let mut f = Fabric::create(cfg(), &old_schema()).unwrap();
    let units = spawn(&mut f, "unit", 700);
    let tanks = spawn(&mut f, "tank", 300);
    let (mass, pos, angle, t) =
        (f.field("Body.mass").unwrap(), f.field("Body.pos").unwrap(), f.field("Wheels.angle").unwrap(), f.field("Buff.t").unwrap());
    let buff = f.schema().find_component("Buff").unwrap();
    for &id in units.iter().chain(&tanks) {
        f.write(id, mass, id as f32 * 0.5);
        f.write(id, pos, [id as f32, -(id as f32)]);
    }
    for &id in &units {
        f.write(id, angle, [id as f32, 1.0, 2.0, 3.0]);
    }
    for &id in tanks.iter().filter(|id| *id % 2 == 0) {
        f.add_component(f.handle(id), buff).unwrap();
        for k in 0..id % 5 {
            f.list_push(id, buff).unwrap();
            f.write_at(id, t, k, (id + k) as u16);
        }
    }
    // holes with bumped generations: their old handles are stale
    let stale: Vec<Handle> = units.iter().filter(|id| *id % 9 == 0).map(|&id| f.handle(id)).collect();
    for &h in &stale {
        f.despawn(h).unwrap();
    }
    let live = |id: &u32| !stale.iter().any(|h| h.id() == *id);
    let probe = Fabric::create(cfg(), &new_schema()).unwrap();
    let p = plan(&f, &probe);
    let before = f.snapshot_vec();
    let n = f.migrate(cfg(), &new_schema(), &p).unwrap();
    assert_eq!(f.snapshot_vec(), before, "the source is untouched");

    let (nmass, npos, ntag, nangle) =
        (n.field("Body.mass").unwrap(), n.field("Body.pos").unwrap(), n.field("Body.tag").unwrap(), n.field("Wheels.angle").unwrap());
    let (nt, npower, narmor) = (n.field("Buff.t").unwrap(), n.field("Buff.power").unwrap(), n.field("Armor.value").unwrap());
    let (nbuff, unit) = (n.schema().find_component("Buff").unwrap(), n.schema().find_pattern("unit").unwrap());
    for &id in units.iter().filter(|id| live(id)) {
        assert!(n.is_alive(f.handle(id)), "handle {id} stays valid");
        assert_eq!(n.pattern_of(id), unit);
        assert_eq!(n.read::<f64>(id, nmass), Some(id as f32 as f64 * 0.5), "cast f32 -> f64");
        assert_eq!(n.read::<[f32; 3]>(id, npos), Some([id as f32, -(id as f32), 7.0]), "two lanes cast, third default");
        assert_eq!(n.read::<u32>(id, ntag), Some(9));
        assert_eq!(n.read::<u32>(id, narmor), Some(3), "new required component: defaults");
        assert_eq!(n.read::<[f32; 6]>(id, nangle), Some([id as f32, 1.0, 2.0, 3.0, 0.5, 0.5]), "4 elements kept, 2 default");
    }
    for &h in &stale {
        assert!(!n.is_alive(h) && n.generation_of(h.id()) == h.generation() + 1, "stale handle {h:?} stays stale");
    }
    for &id in &tanks {
        let want = (id % 2 == 0).then_some(id % 5);
        assert_eq!(n.count(id, nbuff), want, "list of {id}");
        for k in 0..want.unwrap_or(0) {
            assert_eq!(n.read_at::<u16>(id, nt, k), Some((id + k) as u16));
            assert_eq!(n.read_at::<f32>(id, npower, k), Some(1.5));
        }
    }
    assert!(n.field("Health.hp").is_none(), "removed component");
    // the migrated fabric keeps working: holes are refilled with the next generation
    let mut n = n;
    let refill = spawn(&mut n, "unit", 5);
    assert_eq!(refill[0], stale[0].id());
    assert_eq!(n.generation_of(refill[0]), stale[0].generation() + 1);
    let drones = spawn(&mut n, "drone", 10);
    assert!(drones.iter().all(|&id| id >= f.id_page_end() << 8), "new extents start past the old id range");
    n.validate().unwrap();
}

#[test]
fn migration_refuses_to_drop_live_instances() {
    let mut f = Fabric::create(cfg(), &old_schema()).unwrap();
    spawn(&mut f, "tank", 3);
    let s = SchemaBuilder::new()
        .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1)])
        .pattern(PatternSpec::new("unit", &["Body"]).extent_pages(4))
        .build()
        .unwrap();
    let probe = Fabric::create(cfg(), &s).unwrap();
    let p = plan(&f, &probe);
    assert!(f.migrate(cfg(), &s, &p).is_err());
}

#[test]
fn unchanged_streams_are_copied_whole() {
    // same schema except Health gains a field: every other stream keeps its blocks
    let schema = |extra: bool| {
        let mut health = vec![FieldSpec::new("hp", Scalar::F32, 1)];
        if extra {
            health.push(FieldSpec::new("max", Scalar::F32, 1).default_f32(&[9.0]));
        }
        SchemaBuilder::new()
            .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1)])
            .component("Health", health)
            .component("Wheels", vec![FieldSpec::new("angle", Scalar::F32, 1)])
            .component("Buff", vec![FieldSpec::new("t", Scalar::U16, 1)])
            .component("Fire", vec![FieldSpec::new("rate", Scalar::F32, 1)])
            .pattern(
                PatternSpec::new("unit", &["Body", "Health", "Wheels"])
                    .optional(&["Fire", "Buff"])
                    .linear_n("Wheels", 4, true)
                    .lookup1(&["Fire"])
                    .lookup_n(&["Buff"])
                    .extent_pages(4),
            )
            .pattern(PatternSpec::new("tank", &["Body"]).extent_pages(2))
            .build()
            .unwrap()
    };
    let mut f = Fabric::create(cfg(), &schema(false)).unwrap();
    let units = spawn(&mut f, "unit", 2_000);
    let tanks = spawn(&mut f, "tank", 500);
    let (mass, hp, angle, rate, t) = (
        f.field("Body.mass").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Wheels.angle").unwrap(),
        f.field("Fire.rate").unwrap(),
        f.field("Buff.t").unwrap(),
    );
    let (wheels, fire, buff) = (
        f.schema().find_component("Wheels").unwrap(),
        f.schema().find_component("Fire").unwrap(),
        f.schema().find_component("Buff").unwrap(),
    );
    for &id in units.iter().chain(&tanks) {
        f.write(id, mass, id as f32);
    }
    for &id in &units {
        f.write(id, hp, id as f32 * 0.5);
        f.write(id, angle, [id as f32, 1.0, 2.0, 3.0]);
        f.set_count(id, wheels, id % 5);
        if id % 3 == 0 {
            f.add_component(f.handle(id), fire).unwrap();
            f.write(id, rate, 1.0 + id as f32);
        }
        if id % 4 == 0 {
            f.add_component(f.handle(id), buff).unwrap();
            for k in 0..id % 6 {
                f.list_push(id, buff).unwrap();
                f.write_at(id, t, k, (id + k) as u16);
            }
        }
    }
    for &id in units.iter().filter(|id| *id % 13 == 0) {
        f.despawn(f.handle(id)).unwrap();
    }
    let probe = Fabric::create(cfg(), &schema(true)).unwrap();
    let p = plan(&f, &probe);
    let (n, st) = f.migrate_stats(cfg(), &schema(true), &p).unwrap();
    let live = units.iter().filter(|id| *id % 13 != 0).count() as u32;
    assert_eq!(st.instances_converted, live, "only units have Health: {st:?}");
    assert!(st.blocks_copied >= 5, "Body (2 patterns), Wheels, Fire, Buff copied whole: {st:?}");
    for name in ["Body.mass", "Health.hp", "Wheels.angle", "Fire.rate", "Buff.t"] {
        let (of, nf) = (f.field(name).unwrap(), n.field(name).unwrap());
        for &id in units.iter().chain(&tanks) {
            assert_eq!(n.get(id, nf), f.get(id, of), "{name} id {id}");
        }
    }
    let (nw, nfire, nbuff) = (
        n.schema().find_component("Wheels").unwrap(),
        n.schema().find_component("Fire").unwrap(),
        n.schema().find_component("Buff").unwrap(),
    );
    let nmax = n.field("Health.max").unwrap();
    for &id in &units {
        assert_eq!(n.count(id, nw), f.count(id, wheels));
        assert_eq!(n.has(id, nfire), f.has(id, fire));
        assert_eq!(n.count(id, nbuff), f.count(id, buff));
        assert_eq!(n.read::<f32>(id, nmax), f.is_alive(f.handle(id)).then_some(9.0));
    }
    n.validate().unwrap();
}

/// The world of `migration_keeps_ids_generations_and_converts_data`, on any fabric.
fn mixed_world(f: &mut Fabric) {
    let units = spawn(f, "unit", 700);
    let tanks = spawn(f, "tank", 300);
    let (mass, pos, angle, t) =
        (f.field("Body.mass").unwrap(), f.field("Body.pos").unwrap(), f.field("Wheels.angle").unwrap(), f.field("Buff.t").unwrap());
    let buff = f.schema().find_component("Buff").unwrap();
    for &id in units.iter().chain(&tanks) {
        f.write(id, mass, id as f32 * 0.5);
        f.write(id, pos, [id as f32, -(id as f32)]);
    }
    for &id in &units {
        f.write(id, angle, [id as f32, 1.0, 2.0, 3.0]);
    }
    for &id in tanks.iter().filter(|id| *id % 2 == 0) {
        f.add_component(f.handle(id), buff).unwrap();
        for k in 0..id % 5 {
            f.list_push(id, buff).unwrap();
            f.write_at(id, t, k, (id + k) as u16);
        }
    }
    for &id in units.iter().filter(|id| *id % 9 == 0) {
        f.despawn(f.handle(id)).unwrap();
    }
}

/// Same instances, generations and data (every field of every component), same lists.
fn assert_same(a: &Fabric, b: &Fabric) {
    let s = a.schema();
    assert_eq!(a.id_page_end(), b.id_page_end());
    for id in 0..a.id_page_end() << 8 {
        assert_eq!((a.pattern_of(id), a.generation_of(id)), (b.pattern_of(id), b.generation_of(id)), "id {id}");
        for c in 2..s.component_count() {
            assert_eq!(a.count(id, c), b.count(id, c), "count of {} id {id}", s.component_name(c));
            for i in 0..s.component(c).field_count as u32 {
                let name = format!("{}.{}", s.component_name(c), s.field_name(&s.component_field(c, i)));
                let (fa, fb) = (a.field(&name).unwrap(), b.field(&name).unwrap());
                assert_eq!(a.get(id, fa), b.get(id, fb), "{name} id {id}");
            }
        }
    }
}

#[test]
fn in_place_reload_matches_the_copying_migration() {
    let mut a = Fabric::create(cfg(), &old_schema()).unwrap();
    mixed_world(&mut a);
    let mut b = Fabric::create(cfg(), &old_schema()).unwrap();
    mixed_world(&mut b);
    let probe = Fabric::create(cfg(), &new_schema()).unwrap();
    let p = plan(&a, &probe);
    let copied = a.migrate(cfg(), &new_schema(), &p).unwrap();
    let st = b.reload_in_place(&new_schema(), &p).unwrap();
    b.validate().unwrap();
    assert_same(&copied, &b);
    assert!(st.instances_converted > 0, "{st:?}");
    // both keep working the same way
    let (mut copied, mut b) = (copied, b);
    assert_eq!(spawn(&mut copied, "unit", 50), spawn(&mut b, "unit", 50));
    assert_eq!(spawn(&mut copied, "drone", 20), spawn(&mut b, "drone", 20));
    assert_same(&copied, &b);
}

#[test]
fn in_place_reload_leaves_unchanged_streams_where_they_are() {
    // Health gains a field; Body, Wheels (counted LinearN), Fire (Lookup1) and Buff (LookupN) keep
    // their blocks: same addresses before and after
    let schema = |extra: bool| {
        let mut health = vec![FieldSpec::new("hp", Scalar::F32, 1)];
        if extra {
            health.push(FieldSpec::new("max", Scalar::F32, 1).default_f32(&[9.0]));
        }
        SchemaBuilder::new()
            .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1)])
            .component("Health", health)
            .component("Wheels", vec![FieldSpec::new("angle", Scalar::F32, 1)])
            .component("Buff", vec![FieldSpec::new("t", Scalar::U16, 1)])
            .component("Fire", vec![FieldSpec::new("rate", Scalar::F32, 1)])
            .pattern(
                PatternSpec::new("unit", &["Body", "Health", "Wheels"])
                    .optional(&["Fire", "Buff"])
                    .linear_n("Wheels", 4, true)
                    .lookup1(&["Fire"])
                    .lookup_n(&["Buff"])
                    .extent_pages(4),
            )
            .pattern(PatternSpec::new("tank", &["Body"]).extent_pages(2))
            .build()
            .unwrap()
    };
    let mut f = Fabric::create(cfg(), &schema(false)).unwrap();
    let units = spawn(&mut f, "unit", 2_000);
    spawn(&mut f, "tank", 500);
    let (mass, hp, rate, t) =
        (f.field("Body.mass").unwrap(), f.field("Health.hp").unwrap(), f.field("Fire.rate").unwrap(), f.field("Buff.t").unwrap());
    let (fire, buff) = (f.schema().find_component("Fire").unwrap(), f.schema().find_component("Buff").unwrap());
    for &id in &units {
        f.write(id, mass, id as f32);
        f.write(id, hp, id as f32 * 0.5);
        if id % 3 == 0 {
            f.add_component(f.handle(id), fire).unwrap();
            f.write(id, rate, 1.0 + id as f32);
        }
        if id % 4 == 0 {
            f.add_component(f.handle(id), buff).unwrap();
            for k in 0..id % 6 {
                f.list_push(id, buff).unwrap();
                f.write_at(id, t, k, (id + k) as u16);
            }
        }
    }
    let before = Fabric::restore(&f.snapshot_vec()).unwrap();
    let addr = |f: &Fabric, id: u32, name: &str| f.get(id, f.field(name).unwrap()).map(|b| b.as_ptr() as usize);
    let probe: Vec<_> = units.iter().map(|&id| (addr(&f, id, "Body.mass"), addr(&f, id, "Fire.rate"), addr(&f, id, "Buff.t"))).collect();
    let probe_schema = Fabric::create(cfg(), &schema(true)).unwrap();
    let p = plan(&f, &probe_schema);
    let st = f.reload_in_place(&schema(true), &p).unwrap();
    assert_eq!(st.instances_converted, units.len() as u32, "only Health is rebuilt: {st:?}");
    assert!(st.blocks_copied >= 5, "{st:?}");
    for (i, &id) in units.iter().enumerate() {
        assert_eq!(
            (addr(&f, id, "Body.mass"), addr(&f, id, "Fire.rate"), addr(&f, id, "Buff.t")),
            probe[i],
            "unchanged data did not move, id {id}"
        );
        assert_eq!(f.read::<f32>(id, f.field("Health.max").unwrap()), Some(9.0));
        assert_eq!(f.get(id, f.field("Health.hp").unwrap()), before.get(id, hp));
    }
    f.validate().unwrap();
}

#[test]
fn a_failed_in_place_reload_rolls_back() {
    // a 16 MiB arena: the world fits, the rebuilt Health stream (36 bytes per instance) does not
    let small = ArenaConfig { reserve_bytes: 16 << 20, ..Default::default() };
    let schema = |big: bool| {
        let mut health = vec![FieldSpec::new("hp", Scalar::F32, 1)];
        if big {
            health.push(FieldSpec::new("a", Scalar::F32, 4));
            health.push(FieldSpec::new("b", Scalar::F32, 4));
        }
        SchemaBuilder::new()
            .component("Body", vec![FieldSpec::new("mass", Scalar::F32, 1)])
            .component("Health", health)
            .pattern(PatternSpec::new("unit", &["Body", "Health"]).extent_pages(64).block_order(18))
            .build()
            .unwrap()
    };
    let mut f = Fabric::create(small, &schema(false)).unwrap();
    let ids = spawn(&mut f, "unit", 400_000);
    let (mass, hp) = (f.field("Body.mass").unwrap(), f.field("Health.hp").unwrap());
    for &id in &ids {
        f.write(id, mass, id as f32);
        f.write(id, hp, id as f32 * 2.0);
    }
    let before = Fabric::restore(&f.snapshot_vec()).unwrap();
    let probe = Fabric::create(ArenaConfig::default(), &schema(true)).unwrap();
    let p = plan(&f, &probe);
    let err = f.reload_in_place(&schema(true), &p).unwrap_err();
    assert!(matches!(err, se_fabric::FabricError::Arena(_)), "{err:?}");
    f.validate().unwrap();
    assert!(f.field("Health.a").is_none(), "old schema still in place");
    assert_same(&before, &f);
    // and the fabric keeps working: the arena got its memory back
    for &id in ids.iter().step_by(10) {
        f.despawn(f.handle(id)).unwrap();
    }
    spawn(&mut f, "unit", 1_000);
    f.validate().unwrap();
}
