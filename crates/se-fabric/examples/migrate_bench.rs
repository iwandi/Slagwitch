//! M5b/M5c: cost of a config-reload migration on 1M instances.
//!   cargo run -p se-fabric --release --example migrate_bench
//! One field added to one component (the other streams are copied block by block), versus a
//! field added to every component (everything converted per instance), versus a snapshot copy;
//! each also in place (M5c: no second fabric, unchanged streams untouched).
use se_fabric::{ArenaConfig, Fabric, FieldMap, FieldSpec, MigrationPlan, PatternSpec, Scalar, SchemaBuilder};
use std::time::Instant;

const N: u32 = 1_000_000;
const COMPS: [&str; 5] = ["Transform", "Velocity", "Health", "Team", "Ai"];

fn schema(changed: &[&str]) -> Vec<u8> {
    let mut b = SchemaBuilder::new();
    for c in COMPS {
        let mut fields = vec![FieldSpec::new("a", Scalar::F32, 3), FieldSpec::new("b", Scalar::U32, 1)];
        if changed.contains(&c) {
            fields.push(FieldSpec::new("added", Scalar::F32, 1).default_f32(&[1.0]));
        }
        b = b.component(c, fields);
    }
    b.pattern(PatternSpec::new("unit", &COMPS).extent_pages(64).block_order(18)).build().unwrap()
}

fn plan(old: &Fabric, new: &Fabric) -> MigrationPlan {
    let (os, ns) = (old.schema(), new.schema());
    let mut p = MigrationPlan::default();
    for c in 0..ns.component_count() {
        let from = os.find_component(ns.component_name(c));
        p.components.push(from);
        let nf = ns.component(c).field_count as u32;
        let of = from.map_or(0, |o| os.component(o).field_count as u32);
        p.fields.push((0..nf).map(|i| if i < of { FieldMap::Copy(i as u16) } else { FieldMap::Default }).collect());
    }
    p.patterns = (0..ns.pattern_count() as u16).map(|x| if x == 0 { Some(0) } else { os.find_pattern(ns.pattern_name(x)) }).collect();
    p
}

fn main() {
    let cfg = ArenaConfig { reserve_bytes: 8 << 30, min_order: 12, max_order: 22 };
    let mut f = Fabric::create(cfg, &schema(&[])).unwrap();
    let p = f.schema().find_pattern("unit").unwrap();
    f.spawn(p, N, |_| {}).unwrap();
    let bytes = f.snapshot_len();
    println!("world: {N} instances x {} components, {:.0} MiB", COMPS.len(), bytes as f64 / (1 << 20) as f64);

    let t = Instant::now();
    let snap = f.snapshot_vec();
    println!("snapshot copy (memcpy baseline): {:7.1} ms", t.elapsed().as_secs_f64() * 1e3);
    drop(snap);

    for (label, changed) in [("one field added to Health", &["Health"][..]), ("a field added to every component", &COMPS[..])] {
        let s = schema(changed);
        let probe = Fabric::create(cfg, &s).unwrap();
        let pl = plan(&f, &probe);
        drop(probe);
        let t = Instant::now();
        let (n, st) = f.migrate_stats(cfg, &s, &pl).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!(
            "{label:34}: {ms:7.1} ms  ({} blocks / {:.0} MiB copied whole, {} instances converted)",
            st.blocks_copied,
            st.bytes_copied as f64 / (1 << 20) as f64,
            st.instances_converted
        );
        drop(n);
        // the same change in place (M5c): a fresh copy of the world, reloaded without a second fabric
        let mut g = Fabric::restore(&f.snapshot_vec()).unwrap();
        let t = Instant::now();
        let st = g.reload_in_place(&s, &pl).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!(
            "{:34}: {ms:7.1} ms  ({} blocks / {:.0} MiB left in place, {} instances converted)",
            "  in place",
            st.blocks_copied,
            st.bytes_copied as f64 / (1 << 20) as f64,
            st.instances_converted
        );
    }
}
