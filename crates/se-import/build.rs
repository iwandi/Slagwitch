//! Links the self-built Assimp (tools\build-assimp.ps1) and the C shim over it, compiled here with
//! tools\build-assimp-shim.ps1 (MSVC, /MD).
use std::{env, path::PathBuf, process::Command};

const VERSION: &str = "6.0.6";

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let assimp = root.join(format!("third_party/assimp-{VERSION}"));
    if !assimp.join("include/assimp/scene.h").exists() {
        panic!("self-built Assimp not found in {}: run tools/build-assimp.ps1", assimp.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let status = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(root.join("tools/build-assimp-shim.ps1"))
        .arg("-Out")
        .arg(&out)
        .arg("-Version")
        .arg(VERSION)
        .status()
        .expect("failed to run powershell");
    if !status.success() {
        panic!("building the Assimp shim failed");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", assimp.join("lib").display());
    println!("cargo:rustc-link-lib=static=se_assimp");
    // the library name carries the MSVC toolset (assimp-vc145-mt)
    let lib = std::fs::read_dir(assimp.join("lib"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .find(|n| n.starts_with("assimp-") && n.ends_with(".lib"))
        .expect("assimp library");
    println!("cargo:rustc-link-lib=static={}", lib.trim_end_matches(".lib"));
    println!("cargo:rustc-link-lib=static=zlibstatic");
    println!("cargo:rerun-if-changed=shim/se_assimp.cpp");
    println!("cargo:rerun-if-changed=build.rs");
}
