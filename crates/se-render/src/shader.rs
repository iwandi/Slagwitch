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

/// [`compile`] of one entry point `entry` of `stage` into a module of its own.
pub fn compile_entry(src: &Path, include: &Path, out: &Path, entry: &str, stage: &str) -> Result<Vec<u32>, String> {
    let o = std::process::Command::new(se_slang::slangc_path())
        .arg(src)
        .args(["-target", "spirv", "-profile", "spirv_1_6", "-fvk-use-entrypoint-name", "-fvk-use-scalar-layout", "-O2"])
        .args(["-entry", entry, "-stage", stage])
        .arg("-I")
        .arg(se_slang::engine_slang_dir())
        .arg("-I")
        .arg(include)
        .arg("-o")
        .arg(out)
        .output()
        .map_err(|e| format!("failed to start slangc: {e}"))?;
    if !o.status.success() {
        return Err(format!("{entry}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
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

/// The UI pass's compute entry points (`ui.slang`).
pub const UI_COMPUTE: [&str; 5] = ["uiGatherMain", "uiLocalSortMain", "uiMergeMain", "uiScanMain", "uiEmitMain"];

/// The UI pass compiled: the whole module (its draw pipeline) and every compute entry point in
/// a module of its own, in `UI_COMPUTE` order.
pub struct UiSpirv {
    pub module: Vec<u32>,
    pub compute: Vec<Vec<u32>>,
}

/// Compiles the UI pass (`ui.slang`, spec 11 §7) against the `schema.slang` that `compile_scene`
/// wrote into `out_dir`. The compute entry points get a module each: in one module every entry
/// point's interface lists all of the module's groupshared arrays, so each pipeline would be
/// charged for all of them (40 KiB, over the 32 KiB some devices allow).
pub fn compile_ui(out_dir: &Path) -> Result<UiSpirv, String> {
    let src = shader_dir().join("ui.slang");
    // one slangc per entry point (it writes one output per target) and one for the whole
    // module, all at once
    let (module, compute) = std::thread::scope(|sc| {
        let src = &src;
        let whole = sc.spawn(move || compile(src, out_dir, &out_dir.join("ui.spv")));
        let jobs: Vec<_> = UI_COMPUTE
            .iter()
            .map(|e| sc.spawn(move || compile_entry(src, out_dir, &out_dir.join(format!("ui_{e}.spv")), e, "compute")))
            .collect();
        let compute =
            jobs.into_iter().map(|j| j.join().map_err(|_| "slangc thread panicked".to_string())?).collect::<Result<Vec<_>, String>>();
        let module = whole.join().map_err(|_| "slangc thread panicked".to_string())?;
        Ok::<_, String>((module?, compute?))
    })?;
    Ok(UiSpirv { module, compute })
}
