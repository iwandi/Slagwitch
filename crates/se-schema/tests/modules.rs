//! Modules (spec 14 K0): names on a search path, requirements, options, phase placement and
//! component refinement.
use se_schema::config::Gpu;
use std::path::{Path, PathBuf};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

#[test]
fn modules_by_name_requirements_and_order() {
    let p = se_schema::load_project(&data("modules")).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let names: Vec<&str> = p.modules.iter().map(|m| m.cfg.name.as_str()).collect();
    // dependencies first: extra needs core; ui needs render (needs core) and gameplay (needs core
    // and input)
    assert_eq!(names, ["core", "extra", "render", "input", "gameplay", "ui"]);
    assert!(p.has_module("ui") && !p.has_module("nav"));
    assert!(p.components.iter().any(|c| c.name == "Extra") && p.components.iter().any(|c| c.name == "Renderable"));
}

#[test]
fn job_files_follow_modules_options_and_project() {
    let p = se_schema::load_project(&data("modules")).unwrap();
    let files: Vec<String> =
        p.job_files(&["ui.cpu_layout".into()]).iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
    // engine.ron switches extra.fast on, the caller ui.cpu_layout; the project's jobs come last
    assert_eq!(files, ["fast.slang", "gameplay.slang", "players.slang", "relations.slang", "ui_cpu.slang", "game.slang"]);
    let plain: Vec<String> = p.job_files(&[]).iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(plain, ["fast.slang", "gameplay.slang", "players.slang", "relations.slang", "ui.slang", "game.slang"]);
}

#[test]
fn module_phases_are_placed_with_their_repeat_and_clock() {
    let p = se_schema::load_project(&data("modules")).unwrap();
    assert_eq!(p.pipeline.phases, ["player_scan", "players", "think", "extra_pre", "move", "extra_post", "ui", "lifetime"]);
    assert_eq!(p.pipeline.repeat.get("extra_pre"), Some(&2));
    assert_eq!(p.pipeline.phase_clocks.get("extra_post").map(String::as_str), Some("world"));
}

#[test]
fn a_redeclared_component_refines_the_module_one() {
    let p = se_schema::load_project(&data("modules")).unwrap();
    let t = p.components.iter().find(|c| c.name == "Transform").unwrap();
    assert_eq!(t.def.gpu, Gpu::None, "the project's attributes win");
    assert!(t.file.as_ref().unwrap().ends_with("game.ron"));
}

#[test]
fn unknown_modules_and_anchors_are_errors() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-schema-modules-bad");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("modules/odd")).unwrap();
    std::fs::write(dir.join("engine.ron"), "Engine(modules: [\"nosuch\", \"odd\"])").unwrap();
    std::fs::write(dir.join("pipeline.ron"), "Pipeline(phases: [\"a\"])").unwrap();
    std::fs::write(dir.join("modules/odd/module.ron"), "Module(name: \"odd\", phases: [(name: \"p\", place: After(\"zz\"))])").unwrap();
    let errs = se_schema::load_project(&dir).unwrap_err();
    let text = se_schema::report(&errs);
    assert!(text.contains("module \"nosuch\": not found"), "{text}");
    assert!(text.contains("phase \"p\": anchor"), "{text}");
}
