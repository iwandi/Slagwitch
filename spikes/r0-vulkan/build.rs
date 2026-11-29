//! Links vulkan-1.lib from the Vulkan SDK and tells the app where the self-built slangc is.
use std::{env, path::PathBuf};

fn main() {
    let sdk = env::var("VULKAN_SDK").expect("VULKAN_SDK not set (install the Vulkan SDK)");
    println!("cargo:rustc-link-search=native={}", PathBuf::from(&sdk).join("Lib").display());
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");

    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let slangc = env::var("SLANGC").map(PathBuf::from).unwrap_or_else(|_| {
        root.join("../../third_party/slang-src-2026.8/bin/slangc.exe")
    });
    println!("cargo:rustc-env=R0_SLANGC={}", slangc.display());
    println!("cargo:rustc-env=R0_SHADER={}", root.join("shaders/triangle.slang").display());
    println!("cargo:rerun-if-env-changed=SLANGC");
}
