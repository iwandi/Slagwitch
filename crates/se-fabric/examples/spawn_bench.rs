//! Rough M1 numbers: batch spawn / despawn / validate / snapshot cost.
//!   cargo run -p se-fabric --release --example spawn_bench
use se_fabric::{ArenaConfig, Fabric, FieldSpec, PatternSpec, Scalar, SchemaBuilder};
use std::time::Instant;

fn main() {
    let schema = SchemaBuilder::new()
        .component(
            "Transform",
            vec![FieldSpec::new("pos", Scalar::F32, 3), FieldSpec::new("rot", Scalar::F32, 4).default_f32(&[0.0, 0.0, 0.0, 1.0])],
        )
        .component("Velocity", vec![FieldSpec::new("linear", Scalar::F32, 3)])
        .component("Health", vec![FieldSpec::new("hp", Scalar::F32, 1).default_f32(&[100.0])])
        .pattern(PatternSpec::new("unit", &["Transform", "Velocity", "Health"]).extent_pages(64))
        .build()
        .unwrap();
    let mut f = Fabric::create(ArenaConfig::default(), &schema).unwrap();
    let unit = f.schema().find_pattern("unit").unwrap();
    let n = 1_000_000;

    let t = Instant::now();
    let mut runs = 0;
    f.spawn(unit, n, |_| runs += 1).unwrap();
    let spawn = t.elapsed();
    println!("spawn {n} units: {:?} ({:.1} ns/instance, {runs} runs)", spawn, spawn.as_nanos() as f64 / n as f64);

    let t = Instant::now();
    for id in (0..n).step_by(2) {
        let h = f.handle(id);
        f.despawn(h).unwrap();
    }
    let d = t.elapsed();
    println!("despawn {} units: {:?} ({:.1} ns/instance)", n / 2, d, d.as_nanos() as f64 / (n / 2) as f64);

    let t = Instant::now();
    f.spawn(unit, n / 2, |_| {}).unwrap();
    println!("respawn {} into holes: {:?}", n / 2, t.elapsed());

    let t = Instant::now();
    let st = f.validate().unwrap();
    println!("validate: {:?}  {st:?}", t.elapsed());

    let t = Instant::now();
    let img = f.snapshot_vec();
    let s = t.elapsed();
    let t = Instant::now();
    let g = Fabric::restore(&img).unwrap();
    println!("snapshot {:.1} MiB: {:?}, restore+validate: {:?}", img.len() as f64 / (1 << 20) as f64, s, t.elapsed());
    drop(g);
}
