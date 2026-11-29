//! Links slang.lib from the self-built Slang and copies its DLLs next to the binaries that load
//! them (target/<profile>/ for executables, target/<profile>/deps/ for test binaries).
use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let slang = root.join("third_party/slang-src-2026.8");
    if !slang.join("lib/slang.lib").exists() {
        panic!("self-built Slang not found in {}: run tools/build-llvm.ps1 and tools/build-slang.ps1", slang.display());
    }
    println!("cargo:rustc-link-search=native={}", slang.join("lib").display());

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let profile_dir = out.ancestors().nth(3).unwrap().to_path_buf();
    for dir in [profile_dir.clone(), profile_dir.join("deps"), profile_dir.join("examples")] {
        std::fs::create_dir_all(&dir).ok();
        for dll in ["slang.dll", "slang-compiler.dll", "slang-glsl-module.dll", "slang-rt.dll"] {
            let src = slang.join("bin").join(dll);
            if src.exists() {
                std::fs::copy(&src, dir.join(dll)).expect("copy slang dll");
            }
        }
    }

    // canonicalize() yields `\\?\L:\...` on Windows, which PowerShell scripts can't resolve.
    let canon = |p: PathBuf| {
        let c = std::fs::canonicalize(&p).unwrap_or(p);
        let s = c.to_string_lossy();
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
    };
    println!("cargo:rustc-env=SE_SLANGC={}", canon(slang.join("bin/slangc.exe")).display());
    println!("cargo:rustc-env=SE_LINK_SCRIPT={}", canon(root.join("tools/link-kernel-dll.ps1")).display());
    println!("cargo:rustc-env=SE_ENGINE_SLANG={}", canon(PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("slang")).display());
    println!("cargo:rerun-if-changed=build.rs");
}
