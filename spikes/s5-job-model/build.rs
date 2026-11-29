//! Links slang.lib from the self-built Slang and copies its DLLs next to the executable.
use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let slang = root.join("../../third_party/slang-src-2026.8");
    assert!(slang.join("lib/slang.lib").exists(), "build Slang first: tools/build-slang.ps1");
    println!("cargo:rustc-link-search=native={}", slang.join("lib").display());

    // target/<profile>/ = OUT_DIR/../../..
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let exe_dir = out.ancestors().nth(3).unwrap().to_path_buf();
    for dll in ["slang.dll", "slang-compiler.dll", "slang-glsl-module.dll", "slang-rt.dll"] {
        let src = slang.join("bin").join(dll);
        if src.exists() {
            std::fs::copy(&src, exe_dir.join(dll)).expect("copy slang dll");
        }
    }

    println!("cargo:rustc-env=S5_SLANGC={}", slang.join("bin/slangc.exe").display());
    println!("cargo:rustc-env=S5_KERNELS={}", root.join("kernels").display());
    println!("cargo:rustc-env=S5_LINK={}", root.join("../../tools/link-kernel-dll.ps1").display());
    println!("cargo:rerun-if-changed=build.rs");
}
