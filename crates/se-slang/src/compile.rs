//! Compiles user job files + generated entries as ONE module through slang-llvm (D12) into an
//! object, links it into a DLL and reads the per-entry parameter layout from reflection.
use crate::json::{self, Json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Byte layout of one entry parameter (struct uniforms keep their field offsets).
#[derive(Debug, Clone)]
pub struct ParamLayout {
    pub offset: usize,
    pub size: usize,
    pub fields: BTreeMap<String, usize>, // absolute offsets of struct fields
}

/// Parameter-block layout of one generated entry point.
#[derive(Debug, Clone)]
pub struct EntryLayout {
    pub params: BTreeMap<String, ParamLayout>,
    pub size: usize,
}

pub struct Compiled {
    pub dll: PathBuf,
    pub entries: BTreeMap<String, EntryLayout>,
}

fn num(j: &Json, path: &[&str]) -> usize {
    j.at(path).and_then(Json::num).unwrap_or(0.0) as usize
}

pub fn compile(
    search: &[PathBuf],
    sources: &[PathBuf],
    generated: &str,
    out_dir: &Path,
    cpu_features: Option<&str>,
) -> Result<Compiled, String> {
    compile_named("jobs", search, sources, generated, out_dir, cpu_features)
}

/// [`compile`] into `<name>_cpu.dll` (`<name>_generated.slang`, `<name>_cpu.json`): jobs and
/// kernels (spec 15) build side by side in one directory.
pub fn compile_named(
    name: &str,
    search: &[PathBuf],
    sources: &[PathBuf],
    generated: &str,
    out_dir: &Path,
    cpu_features: Option<&str>,
) -> Result<Compiled, String> {
    let gen_path = out_dir.join(format!("{name}_generated.slang"));
    std::fs::write(&gen_path, generated).map_err(|e| format!("{}: {e}", gen_path.display()))?;
    let obj = out_dir.join(format!("{name}_cpu.obj"));
    let dll = out_dir.join(format!("{name}_cpu.dll"));
    let refl = out_dir.join(format!("{name}_cpu.json"));
    let module = format!("{name}_cpu");

    let mut cmd = Command::new(env!("SE_SLANGC"));
    cmd.env("SLANG_LLVM_SCALARIZE", "1");
    for s in sources {
        cmd.arg(s);
    }
    cmd.arg(&gen_path);
    for p in search {
        cmd.arg("-I").arg(p);
    }
    cmd.args([
        "-module-name",
        module.as_str(),
        "-target",
        "object-code",
        "-O3",
        "-emit-cpu-via-llvm",
        "-fvk-use-c-layout",
        "-matrix-layout-row-major",
    ]);
    if let Some(f) = cpu_features {
        cmd.args(["-llvm-features", f]);
    }
    cmd.arg("-o").arg(&obj).arg("-reflection-json").arg(&refl);
    let o = cmd.output().map_err(|e| format!("cannot start slangc: {e}"))?;
    if !o.status.success() {
        return Err(format!("slangc failed:\n{}", String::from_utf8_lossy(&o.stderr)));
    }
    let o = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", env!("SE_LINK_SCRIPT"), "-Obj"])
        .arg(&obj)
        .arg("-Out")
        .arg(&dll)
        .output()
        .map_err(|e| format!("cannot start link script: {e}"))?;
    if !o.status.success() {
        return Err(format!("link failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    }

    let text = std::fs::read_to_string(&refl).map_err(|e| e.to_string())?;
    let (entries, _) = read_reflection(&text)?;
    Ok(Compiled { dll, entries })
}

/// Entry layouts from `-reflection-json` output, and every entry parameter's JSON (kernels read
/// their buffers' element layouts from it).
pub fn read_reflection(text: &str) -> Result<(BTreeMap<String, EntryLayout>, Json), String> {
    let j = json::parse(text)?;
    let mut entries = BTreeMap::new();
    for e in j.get("entryPoints").map(Json::arr).unwrap_or(&[]) {
        let name = e.get("name").and_then(Json::str).unwrap_or("").to_string();
        let mut params = BTreeMap::new();
        let mut size = 0;
        for p in e.get("parameters").map(Json::arr).unwrap_or(&[]) {
            if p.get("binding").is_none() {
                continue;
            }
            let off = num(p, &["binding", "offset"]);
            let sz = num(p, &["binding", "size"]);
            size = size.max(off + sz);
            let fields = p
                .at(&["type", "fields"])
                .map(Json::arr)
                .unwrap_or(&[])
                .iter()
                .map(|f| (f.get("name").and_then(Json::str).unwrap_or("").to_string(), off + num(f, &["binding", "offset"])))
                .collect();
            params.insert(p.get("name").and_then(Json::str).unwrap_or("").to_string(), ParamLayout { offset: off, size: sz, fields });
        }
        entries.insert(name, EntryLayout { params, size });
    }
    Ok((entries, j))
}
