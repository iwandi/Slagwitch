//! Compiles user jobs + generated entries as ONE module through slang-llvm (D12) and links a DLL.
//! Returns the per-entry parameter layout read from slangc's reflection JSON.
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

#[derive(Debug, Clone)]
pub struct EntryLayout {
    pub params: BTreeMap<String, ParamLayout>,
    pub size: usize,
}

pub struct Compiled {
    pub dll: PathBuf,
    pub entries: BTreeMap<String, EntryLayout>,
    pub compile_ms: f64,
}

fn num(j: &Json, path: &[&str]) -> usize {
    j.at(path).and_then(Json::num).unwrap_or(0.0) as usize
}

pub fn compile(slangc: &str, kernels: &str, user_file: &str, generated: &str, out_dir: &Path, link_script: &str) -> Result<Compiled, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let gen_path = out_dir.join("jobs_generated.slang");
    std::fs::write(&gen_path, generated).map_err(|e| e.to_string())?;
    let obj = out_dir.join("jobs_cpu.obj");
    let dll = out_dir.join("jobs_cpu.dll");
    let refl = out_dir.join("jobs_cpu.json");

    let t = std::time::Instant::now();
    let o = Command::new(slangc)
        .env("SLANG_LLVM_SCALARIZE", "1")
        .arg(user_file)
        .arg(&gen_path)
        .args(["-I", kernels, "-module-name", "jobs_cpu"])
        .args(["-target", "object-code", "-O3", "-emit-cpu-via-llvm", "-fvk-use-c-layout"])
        .args(["-llvm-features", "+avx2,+fma"])
        .arg("-o")
        .arg(&obj)
        .arg("-reflection-json")
        .arg(&refl)
        .output()
        .map_err(|e| format!("slangc: {e}"))?;
    if !o.status.success() {
        return Err(format!("slangc failed:\n{}", String::from_utf8_lossy(&o.stderr)));
    }
    let o = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", link_script, "-Obj"])
        .arg(&obj)
        .arg("-Out")
        .arg(&dll)
        .output()
        .map_err(|e| format!("link: {e}"))?;
    if !o.status.success() {
        return Err(format!("link failed:\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    }
    let compile_ms = t.elapsed().as_secs_f64() * 1e3;

    let text = std::fs::read_to_string(&refl).map_err(|e| e.to_string())?;
    let j = json::parse(&text)?;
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
    Ok(Compiled { dll, entries, compile_ms })
}
