//! Slang → SPIR-V for the scene pass (spec 07 §2, §4.2): `render.slang` is compiled per project
//! against the project's generated `schema.slang`, so the GPU reads components with the same
//! generated loaders as the CPU jobs.
use se_fabric::Schema;
use std::path::{Path, PathBuf};

/// Directory of the engine's render shaders (`render.slang`).
pub fn shader_dir() -> PathBuf {
    PathBuf::from(env!("SE_RENDER_SHADERS"))
}

/// Compiles `src` to SPIR-V 1.6 with scalar (C) layout. Include paths: the engine's
/// `fabric.slang`, `include` (holding `schema.slang`) and the shader's own directory.
pub fn compile(src: &Path, include: &Path, out: &Path) -> Result<Vec<u32>, String> {
    let o = std::process::Command::new(se_slang::slangc_path())
        .arg(src)
        .args(["-target", "spirv", "-profile", "spirv_1_6", "-fvk-use-entrypoint-name", "-fvk-use-scalar-layout", "-O2"])
        .arg("-I")
        .arg(se_slang::engine_slang_dir())
        .arg("-I")
        .arg(include)
        .arg("-o")
        .arg(out)
        .output()
        .map_err(|e| format!("failed to start slangc: {e}"))?;
    if !o.status.success() {
        return Err(format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    }
    let bytes = std::fs::read(out).map_err(|e| e.to_string())?;
    ash::util::read_spv(&mut std::io::Cursor::new(bytes)).map_err(|e| e.to_string())
}

/// Writes the project's `schema.slang` into `out_dir` and compiles `render.slang` against it.
pub fn compile_scene(schema: &Schema, out_dir: &Path) -> Result<Vec<u32>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let module = se_slang::schema_module(schema)?;
    let path = out_dir.join("schema.slang");
    // keep the file (and its timestamp) when unchanged
    if std::fs::read_to_string(&path).ok().as_deref() != Some(module.as_str()) {
        std::fs::write(&path, &module).map_err(|e| e.to_string())?;
    }
    compile(&shader_dir().join("render.slang"), out_dir, &out_dir.join("render.spv"))
}

/// Compiles the procedural shapes (`proc.slang`, spec 12 §4) against `out_dir`'s `schema.slang`.
pub fn compile_proc(out_dir: &Path) -> Result<Vec<u32>, String> {
    compile(&shader_dir().join("proc.slang"), out_dir, &out_dir.join("proc.spv"))
}

/// Compiles the UI pass (`ui.slang`, spec 11 §7) against the `schema.slang` that `compile_scene`
/// wrote into `out_dir`.
pub fn compile_ui(out_dir: &Path) -> Result<Vec<u32>, String> {
    compile(&shader_dir().join("ui.slang"), out_dir, &out_dir.join("ui.spv"))
}
