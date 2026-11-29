//! Links the self-built msdfgen and FreeType (tools\build-msdfgen.ps1, tools\build-freetype.ps1)
//! and the C shim over them, compiled here with tools\build-msdf-shim.ps1 (MSVC, /MD).
use std::{env, path::PathBuf, process::Command};

const MSDFGEN: &str = "1.13.1";
const FREETYPE: &str = "2.15.0";

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let msdfgen = root.join(format!("third_party/msdfgen-{MSDFGEN}"));
    let freetype = root.join(format!("third_party/freetype-{FREETYPE}"));
    if !msdfgen.join("include/msdfgen.h").exists() {
        panic!("self-built msdfgen not found in {}: run tools/build-freetype.ps1, then tools/build-msdfgen.ps1", msdfgen.display());
    }
    if !freetype.join("lib/freetype.lib").exists() {
        panic!("self-built FreeType not found in {}: run tools/build-freetype.ps1", freetype.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let status = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(root.join("tools/build-msdf-shim.ps1"))
        .arg("-Out")
        .arg(&out)
        .arg("-Version")
        .arg(MSDFGEN)
        .arg("-FreetypeVersion")
        .arg(FREETYPE)
        .status()
        .expect("failed to run powershell");
    if !status.success() {
        panic!("building the msdfgen shim failed");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", msdfgen.join("lib").display());
    println!("cargo:rustc-link-search=native={}", freetype.join("lib").display());
    println!("cargo:rustc-link-lib=static=se_msdf");
    println!("cargo:rustc-link-lib=static=msdfgen-ext");
    println!("cargo:rustc-link-lib=static=msdfgen-core");
    println!("cargo:rustc-link-lib=static=freetype");
    println!("cargo:rerun-if-changed=shim/se_msdf.cpp");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=SE_FONT_ASSETS={}", root.join("assets/fonts").display());
}
