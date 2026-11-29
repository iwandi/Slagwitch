#![allow(dead_code)]
use se_fabric::{ArenaConfig, Fabric, FieldSpec, PatternSpec, Scalar, SchemaBuilder};

pub fn small_arena() -> ArenaConfig {
    ArenaConfig { reserve_bytes: 1 << 30, min_order: 12, max_order: 22 }
}

/// Test schema: Transform{pos f32x3, rot f32x4 (default identity)}, Velocity{linear f32x3},
/// Health{hp, max (default 100)}, Alive (tag). Patterns: unit (16-page extents), bullet (4).
pub fn schema() -> Vec<u8> {
    SchemaBuilder::new()
        .epoch(1)
        .component(
            "Transform",
            vec![FieldSpec::new("pos", Scalar::F32, 3), FieldSpec::new("rot", Scalar::F32, 4).default_f32(&[0.0, 0.0, 0.0, 1.0])],
        )
        .component("Velocity", vec![FieldSpec::new("linear", Scalar::F32, 3)])
        .component(
            "Health",
            vec![FieldSpec::new("hp", Scalar::F32, 1).default_f32(&[100.0]), FieldSpec::new("max", Scalar::F32, 1).default_f32(&[100.0])],
        )
        .component("Alive", vec![])
        .pattern(PatternSpec::new("unit", &["Transform", "Velocity", "Health", "Alive"]).extent_pages(16))
        .pattern(PatternSpec::new("bullet", &["Transform", "Velocity"]).extent_pages(4).block_order(13))
        .build()
        .expect("schema")
}

pub fn fabric() -> Fabric {
    Fabric::create(small_arena(), &schema()).expect("fabric")
}

/// Collects spawned ids.
pub fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).expect("pattern");
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).expect("spawn");
    ids
}

/// Tiny deterministic RNG (xorshift64*).
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
