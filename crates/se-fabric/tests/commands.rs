//! M4c: command types in the schema (flagged components, optional InstanceRef key).
use se_fabric::{FieldSpec, PatternSpec, Scalar, Schema, SchemaBuilder};

fn hit() -> Vec<FieldSpec> {
    vec![FieldSpec::new("amount", Scalar::F32, 1), FieldSpec::new("target", Scalar::U64, 1)]
}

#[test]
fn commands_are_flagged_and_keyed() {
    let bytes = SchemaBuilder::new()
        .component("Health", vec![FieldSpec::new("hp", Scalar::F32, 1)])
        .command("Hit", hit(), Some("target"))
        .command("Tick", vec![FieldSpec::new("n", Scalar::U32, 1)], None)
        .pattern(PatternSpec::new("unit", &["Health"]))
        .build()
        .unwrap();
    let s = Schema::parse(&bytes).unwrap();
    let (health, hit, tick) = (s.find_component("Health").unwrap(), s.find_component("Hit").unwrap(), s.find_component("Tick").unwrap());
    assert!(!s.is_command(health) && s.command_key(health).is_none());
    assert!(s.is_command(hit) && s.command_key(hit) == Some(1));
    assert!(s.is_command(tick) && s.command_key(tick).is_none());
}

#[test]
fn bad_event_definitions_are_rejected() {
    let key_type = SchemaBuilder::new().command("Hit", hit(), Some("amount")).build().unwrap_err();
    assert!(key_type.contains("key field amount must be an InstanceRef"), "{key_type}");
    let key_missing = SchemaBuilder::new().command("Hit", hit(), Some("who")).build().unwrap_err();
    assert!(key_missing.contains("key field who does not exist"), "{key_missing}");
    let empty = SchemaBuilder::new().command("Ping", vec![], None).build().unwrap_err();
    assert!(empty.contains("needs at least one field"), "{empty}");
    let in_pattern = SchemaBuilder::new().command("Hit", hit(), None).pattern(PatternSpec::new("p", &["Hit"])).build().unwrap_err();
    assert!(in_pattern.contains("Hit is a command or asset type"), "{in_pattern}");
}
