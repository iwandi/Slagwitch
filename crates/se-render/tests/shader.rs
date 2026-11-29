use std::path::Path;

fn data() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/scene")
}

#[test]
fn scene_shader_compiles_against_the_project_schema() {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f = se_fabric::Fabric::create(c.arena, &c.schema).unwrap();
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-render/shader");
    let spv = se_render::shader::compile_scene(&f.schema(), &out).unwrap_or_else(|e| panic!("{e}"));
    assert!(spv.len() > 100 && spv[0] == 0x0723_0203, "SPIR-V magic");
}
