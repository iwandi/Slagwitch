//! Compiles `kernels/s1.slang` with slangc:
//!  - `shader-sharedlib` -> DLL loaded at runtime (Slang drives MSVC as downstream compiler)
//!  - `cpp`              -> generated C++ kept for ABI inspection
use std::{env, path::PathBuf, process::Command};

fn slangc() -> PathBuf {
    if let Ok(p) = env::var("SLANGC") {
        return p.into();
    }
    if let Ok(sdk) = env::var("VULKAN_SDK") {
        let p = PathBuf::from(sdk).join("Bin").join("slangc.exe");
        if p.exists() {
            return p;
        }
    }
    "slangc".into()
}

fn run(args: &[&str]) {
    let out = Command::new(slangc())
        .args(args)
        .output()
        .expect("failed to start slangc (set SLANGC or VULKAN_SDK)");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // MSVC C5051 ([[unlikely]] needs C++20) is noise from the Slang prelude.
    for line in stderr.lines().filter(|l| !l.contains("C5051")) {
        println!("cargo:warning=slangc: {line}");
    }
    assert!(out.status.success(), "slangc failed: {args:?}");
}

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let dll = out_dir.join("s1_kernels.dll");
    let cpp = out_dir.join("s1_generated.cpp");
    let src = "kernels/s1.slang";

    run(&[src, "-target", "shader-sharedlib", "-O3", "-o", dll.to_str().unwrap()]);
    run(&[src, "-target", "cpp", "-o", cpp.to_str().unwrap()]);

    println!("cargo:rerun-if-changed={src}");
    println!("cargo:rerun-if-env-changed=SLANGC");
    println!("cargo:rustc-env=S1_KERNEL_DLL={}", dll.display());
    println!("cargo:rustc-env=S1_GENERATED_CPP={}", cpp.display());
}
