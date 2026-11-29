//! RON loading and compilation (spec 05) end to end into se-fabric.
use se_fabric::Fabric;
use se_schema::config::*;
use se_schema::{Project, compile, encode_default, load_and_compile, load_project, parse_str, report};
use std::path::{Path, PathBuf};

fn data(dir: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(dir)
}

#[test]
fn spec05_examples_parse_verbatim() {
    let p = load_project(&data("spec05")).unwrap_or_else(|e| panic!("spec 05 examples must parse:\n{}", report(&e)));
    let names: Vec<&str> = p.components.iter().map(|c| c.name.as_str()).collect();
    for c in ["Transform", "Velocity", "Health", "Alive", "Frozen", "Buff", "Inventory", "UiRect"] {
        assert!(names.contains(&c), "component {c} missing: {names:?}");
    }
    assert_eq!(p.engine.fabric.arena_reserve.0, 16 << 30);
    assert_eq!(p.engine.fabric.decommit, Decommit::Lazy);
    assert_eq!(p.engine.slang.dev_backend, Backend::Jit);
    assert_eq!(p.commands.len(), 1);
    assert_eq!(p.spatial.len(), 2);
    let unit = &p.patterns.iter().find(|x| x.name == "unit").unwrap().def;
    assert_eq!(unit.storage["Inventory"], Storage::LinearN { repeat: 8, counted: Some(true), block_order: None, layout: None });
    assert_eq!(unit.storage["Buff"], Storage::LookupN { block_order: None });
    let inv = &p.components.iter().find(|c| c.name == "Inventory").unwrap().def;
    assert_eq!(inv.split, Split::Field);
    let max = p.components.iter().find(|c| c.name == "Health").unwrap().def.fields.iter().find(|f| f.name == "max").unwrap().clone();
    assert_eq!(max.migrate, Some(Migrate::Cast));
}

#[test]
fn spec05_examples_compile() {
    // every storage format of spec 05 compiles since M6a (Spatial: index, components Linear1)
    let p = load_project(&data("spec05")).unwrap();
    let c = compile(&p).unwrap_or_else(|e| panic!("{}", report(&e)));
    let s = se_fabric::Schema::parse(&c.schema).unwrap();
    let (world, ui) = (s.find_domain("world").unwrap(), s.find_domain("ui").unwrap());
    assert_eq!((s.domain(world).dims, s.domain(ui).dims), (3, 2));
    assert_eq!(s.domain(world).cells(0), 512, "8192 / 16");
    let boid = s.find_pattern("boid").unwrap();
    assert_eq!(s.pattern_domain(boid), Some(world));
    let transform = s.find_component("Transform").unwrap();
    assert!(s.pattern_entry(boid, transform).unwrap().grouped());
}

#[test]
fn m1_project_compiles_and_runs_on_the_fabric() {
    let c = load_and_compile(&data("m1")).unwrap_or_else(|e| panic!("{}", report(&e)));
    assert_eq!(c.arena.reserve_bytes, 1 << 30);
    let w = report(&c.warnings);
    assert!(!w.contains("command \"Damage\""), "commands are compiled since M4c: {w}");

    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let s = f.schema();
    // commands are schema entries flagged COMP_COMMAND; Damage has no key field
    let dmg = s.find_component("Damage").unwrap();
    assert!(s.is_command(dmg) && s.command_key(dmg).is_none());
    // components from two files merged (core.ron, gameplay.ron)
    for n in ["Transform", "Velocity", "Alive", "Health", "Team"] {
        assert!(s.find_component(n).is_some(), "{n}");
    }
    let unit = s.find_pattern("unit").unwrap();
    let mut ids = Vec::new();
    f.spawn(unit, 1000, |r| ids.extend(r)).unwrap();
    let id = ids[500];
    assert_eq!(f.read::<f32>(id, f.field("Health.hp").unwrap()), Some(100.0));
    assert_eq!(f.read::<f32>(id, f.field("Health.max").unwrap()), Some(100.0), "integer literal default on F32");
    assert_eq!(f.read::<[f32; 4]>(id, f.field("Transform.rot").unwrap()), Some([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(f.read::<u16>(id, f.field("Team.id").unwrap()), Some(3));
    assert_eq!(f.read::<[u8; 4]>(id, f.field("Team.flags").unwrap()), Some([1, 2, 3, 4]), "Array(U8, 4) default");
    let bullet = f.schema().find_pattern("bullet").unwrap();
    f.spawn(bullet, 100, |_| {}).unwrap();
    f.validate().unwrap();
}

#[test]
fn parse_errors_have_file_line_and_column() {
    let bad = "#![enable(implicit_some)]\nSchema(\n    components: {\n        \"A\": (fields: [ (name: \"x\", ty: F33) ]),\n    },\n)\n";
    let e = parse_str::<Schema>(Some(Path::new("schema/bad.ron")), bad).unwrap_err();
    assert_eq!(e.line, Some(4), "{e}");
    assert!(e.to_string().starts_with("schema/bad.ron:4:"), "{e}");
    assert!(e.message.contains("F33"), "{e}");
}

#[test]
fn top_level_type_name_is_checked() {
    assert!(parse_str::<Schema>(None, "Schema(components: {})").is_ok());
    let e = parse_str::<Schema>(None, "Patterns(components: {})").unwrap_err();
    assert!(e.message.contains("Schema") || e.message.contains("Patterns"), "{e}");
    assert!(parse_str::<Engine>(None, "Engine(fabric: (min_order: 12, bogus: 1))").is_err(), "unknown fields rejected");
}

#[test]
fn duplicates_across_files_and_semantic_errors() {
    let mut p = Project::default();
    let mut errs = Vec::new();
    let a: Schema = parse_str(None, r#"Schema(components: { "A": (fields: [(name: "v", ty: F32x3, default: [1.0])]) })"#).unwrap();
    let b: Schema = parse_str(None, r#"Schema(components: { "A": (fields: []), "core.x": (fields: []) })"#).unwrap();
    p.add_schema(a, Some(Path::new("schema/a.ron")), &mut errs);
    p.add_schema(b, Some(Path::new("schema/b.ron")), &mut errs);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("duplicate component \"A\" (also defined in schema/a.ron)"), "{}", errs[0]);

    let pats: Patterns = parse_str(
        None,
        r#"Patterns({
            "p": (components: ["A", "Missing"]),
            "q": (id_pool: (name: "p", reuse: Fifo, extent_pages: 12), components: ["A"]),
        })"#,
    )
    .unwrap();
    p.add_patterns(pats, Some(Path::new("patterns/p.ron")), &mut errs);
    let text = report(&compile(&p).err().unwrap());
    for needle in [
        "A.v: default has 1 value(s), field has 3 lane(s)",
        "the \"core.\" prefix is reserved",
        "unknown component \"Missing\"",
        "id pool \"p\" is already used by pattern \"p\"",
        "reuse: Fifo is not implemented",
        "extent_pages = 12 must be a power of two",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

#[test]
fn byte_sizes_and_defaults() {
    assert_eq!(parse_byte_size("16GiB"), Some(16 << 30));
    assert_eq!(parse_byte_size("512MiB"), Some(512 << 20));
    assert_eq!(parse_byte_size("4096"), Some(4096));
    assert_eq!(parse_byte_size("12 parsecs"), None);
    let e: Engine = parse_str(None, "Engine(fabric: (arena_reserve: 1048576))").unwrap();
    assert_eq!(e.fabric.arena_reserve.0, 1 << 20);

    use se_fabric::Scalar;
    assert_eq!(encode_default(Scalar::F16, 1, &DefaultValue::Num(1.0)).unwrap(), 0x3C00u16.to_le_bytes());
    assert_eq!(encode_default(Scalar::F16, 1, &DefaultValue::Num(-2.5)).unwrap(), 0xC100u16.to_le_bytes());
    assert_eq!(encode_default(Scalar::Bool32, 1, &DefaultValue::Bool(true)).unwrap(), 1u32.to_le_bytes());
    assert!(encode_default(Scalar::U8, 1, &DefaultValue::Num(300.0)).is_err(), "out of range");
    assert!(encode_default(Scalar::I32, 1, &DefaultValue::Num(1.5)).is_err(), "not integral");
    assert_eq!(encode_default(Scalar::I16, 1, &DefaultValue::Num(-7.0)).unwrap(), (-7i16).to_le_bytes());
}

#[test]
fn lookup1_storage_and_optional_components() {
    use se_fabric::Format;
    let mut p = Project::default();
    let mut errs = Vec::new();
    let s: Schema = parse_str(
        None,
        r#"Schema(components: {
            "T": (fields: [(name: "p", ty: F32x3)]),
            "H": (fields: [(name: "hp", ty: F32, default: 100.0)]),
            "Fire": (fields: [(name: "burn", ty: F32)]),
            "Stun": (fields: [(name: "t", ty: F32)]),
        })"#,
    )
    .unwrap();
    p.add_schema(s, None, &mut errs);
    let pats: Patterns = parse_str(
        None,
        r#"Patterns({
            "a": (components: ["T", "H"], optional: ["Fire", "Stun"], storage: { "H": Lookup1(), "Fire": Lookup1() }),
            "b": (components: ["T"], optional: ["Fire"], default: Lookup1(), storage: { "T": Linear1() }),
        })"#,
    )
    .unwrap();
    p.add_patterns(pats, None, &mut errs);
    assert!(errs.is_empty());
    let c = compile(&p).unwrap_or_else(|e| panic!("{}", report(&e)));
    let f = Fabric::create(se_fabric::ArenaConfig { reserve_bytes: 1 << 28, min_order: 12, max_order: 20 }, &c.schema).unwrap();
    let s = f.schema();
    let fmt = |pat: &str, comp: &str| {
        let e = s.pattern_entry(s.find_pattern(pat).unwrap(), s.find_component(comp).unwrap()).unwrap();
        (e.format == Format::Lk1 as u8, e.optional())
    };
    assert_eq!(fmt("a", "T"), (false, false));
    assert_eq!(fmt("a", "H"), (true, false));
    assert_eq!(fmt("a", "Fire"), (true, true));
    assert_eq!(fmt("a", "Stun"), (false, true));
    assert_eq!(fmt("b", "T"), (false, false), "override beats Lookup1 default");
    assert_eq!(fmt("b", "Fire"), (true, true));

    let bad: Patterns = parse_str(None, r#"Patterns({ "c": (components: ["T"], optional: ["T"]) })"#).unwrap();
    p.add_patterns(bad, None, &mut errs);
    let text = report(&compile(&p).err().unwrap());
    assert!(text.contains("listed in both components and optional"), "{text}");
}

/// Spec 09 §4 (A0/A1): asset types and animation channels compile into the schema with their
/// generated types; interpolations that do not fit the field and name clashes are errors.
#[test]
fn animation_channels_generate_their_types() {
    let text = r#"Schema(
        components: {
            "Door": (fields: [(name: "open", ty: F32), (name: "state", ty: U32)]),
            "Pose": (fields: [(name: "rot", ty: F32x4)]),
        },
        assets: { "Curve": (fields: [(name: "t", ty: F32), (name: "v", ty: F32)]) },
        animation: {
            "Door.open": (interp: Linear, events: true),
            "Door.state": (interp: Step, phase: "tweens"),
            "Pose.rot": (interp: Rotation),
        },
    )"#;
    let mut p = Project::default();
    let mut errs = Vec::new();
    p.add_schema(parse_str(None, text).unwrap(), None, &mut errs);
    p.add_patterns(parse_str(None, r#"Patterns({ "door": (components: ["Door", "Animator_Door_open"]) })"#).unwrap(), None, &mut errs);
    assert!(errs.is_empty());
    // compile expands the channels of a project built in code
    let c = compile(&p).unwrap_or_else(|e| panic!("{}", report(&e)));
    let f = Fabric::create(c.arena, &c.schema).unwrap();
    let s = f.schema();
    assert_eq!(s.channel_count(), 3);
    let curve = s.find_component("Curve").unwrap();
    assert!(s.is_asset(curve) && !s.is_command(curve) && s.is_type_only(curve));
    let open = s.find_channel(s.find_component("Door").unwrap(), 0).unwrap();
    let ch = s.channel(open);
    assert!(ch.events() && ch.interp() == se_fabric::Interp::Linear);
    assert_eq!(s.component_name(ch.command), "Anim_Door_open");
    assert_eq!(s.command_key(ch.command), Some(0), "contributions are keyed by their target");
    assert!(s.is_asset(ch.keys) && s.component_name(ch.animator) == "Animator_Door_open");
    assert_eq!(s.channel_phase(open), "animate");
    assert_eq!(s.channel_phase(s.find_channel(s.find_component("Door").unwrap(), 1).unwrap()), "tweens");
    assert!(s.find_component("AnimEvent").is_some_and(|e| s.is_command(e)));
    assert!(f.field("Animator_Door_open.speed").is_some());

    let bad = r#"Schema(
        components: { "Door": (fields: [(name: "open", ty: F32), (name: "id", ty: U32)]), "Anim_Door_open": (fields: [(name: "x", ty: F32)]) },
        animation: { "Door.id": (interp: Linear), "Door.open": (interp: Rotation), "Door.shut": (interp: Step) },
    )"#;
    let mut p = Project::default();
    p.add_schema(parse_str(None, bad).unwrap(), None, &mut errs);
    p.expand_animation(&mut errs);
    let e = report(&errs);
    assert!(e.contains("\"Door.id\": interp Linear does not apply to U32"), "{e}");
    assert!(e.contains("\"Door.open\": interp Rotation does not apply to F32"), "{e}");
    assert!(e.contains("\"Door.shut\": no such component field"), "{e}");
    let clash = r#"Schema(
        components: { "Door": (fields: [(name: "open", ty: F32)]), "Anim_Door_open": (fields: [(name: "x", ty: F32)]) },
        animation: { "Door.open": (interp: Linear) },
    )"#;
    let (mut p, mut errs) = (Project::default(), Vec::new());
    p.add_schema(parse_str(None, clash).unwrap(), None, &mut errs);
    p.expand_animation(&mut errs);
    assert!(report(&errs).contains("its generated type Anim_Door_open is already defined"), "{}", report(&errs));
}
