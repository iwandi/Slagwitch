//! Snapshot / restore round trip (spec 01 §9): the image is the arena itself, valid at any base.
mod common;
use common::{fabric, spawn};
use se_fabric::Fabric;

#[test]
fn snapshot_restore_roundtrip() {
    let mut f = fabric();
    let units = spawn(&mut f, "unit", 9_000);
    let bullets = spawn(&mut f, "bullet", 2_500);
    let (pos, hp) = (f.field("Transform.pos").unwrap(), f.field("Health.hp").unwrap());
    for &id in units.iter().chain(&bullets) {
        f.write(id, pos, [id as f32, 0.5, -(id as f32)]);
    }
    for &id in units.iter().step_by(3) {
        f.write(id, hp, 1.0 + id as f32);
    }
    for &id in units.iter().step_by(7) {
        f.despawn(f.handle(id)).unwrap();
    }
    let before = f.validate().unwrap();

    let image = f.snapshot_vec();
    let g = Fabric::restore(&image).expect("restore");
    assert_ne!(g.arena().base(), f.arena().base(), "restored at a different address");
    let after = g.validate().unwrap();
    assert_eq!(before, after, "identical block/instance statistics");

    for id in 0..16_000u32 {
        assert_eq!(f.pattern_of(id), g.pattern_of(id));
        assert_eq!(f.handle(id), g.handle(id));
        assert_eq!(f.read::<[f32; 3]>(id, pos), g.read::<[f32; 3]>(id, pos));
        assert_eq!(f.read::<f32>(id, hp), g.read::<f32>(id, hp));
    }

    // The restored fabric keeps working: allocator + pools state came along.
    let mut g = g;
    let reused = spawn(&mut g, "unit", 3);
    assert_eq!(reused, vec![0, 7, 14], "lowest freed ids after restore");
    g.validate().unwrap();
}

#[test]
fn restore_rejects_garbage() {
    assert!(Fabric::restore(&[0u8; 8192]).is_err());
    let f = fabric();
    let mut image = f.snapshot_vec();
    image.truncate(image.len() - 4096);
    assert!(Fabric::restore(&image).is_err(), "truncated image rejected");
}

#[test]
fn save_and_load_file() {
    let mut f = fabric();
    spawn(&mut f, "unit", 100);
    let path = std::env::temp_dir().join(format!("se-fabric-test-{}.snap", std::process::id()));
    f.save(&path).unwrap();
    let g = Fabric::load(&path).unwrap().unwrap();
    std::fs::remove_file(&path).ok();
    assert_eq!(g.validate().unwrap().live_instances, 100);
}
