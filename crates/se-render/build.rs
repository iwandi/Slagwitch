//! Links vulkan-1.lib from the Vulkan SDK and points the crate at its shaders.
use std::{env, path::PathBuf};

fn main() {
    let sdk = env::var("VULKAN_SDK").expect("VULKAN_SDK not set (install the Vulkan SDK)");
    println!("cargo:rustc-link-search=native={}", PathBuf::from(&sdk).join("Lib").display());
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rustc-env=SE_RENDER_SHADERS={}", root.join("shaders").display());
}
