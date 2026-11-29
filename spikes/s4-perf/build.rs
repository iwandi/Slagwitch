//! Compiles kernels/s4.slang into one DLL per configuration.
//!  - msvc*:  `-target shader-sharedlib` (Slang drives the MSVC C++ downstream)
//!  - llvm*:  `-target object-code -emit-cpu-via-llvm` (Slang's own LLVM backend, slang-llvm),
//!            then linked into a DLL by tools/link-kernel-dll.ps1
//! Uses the self-built slangc in third_party/slang-src-2026.8 when present.
use std::{env, path::PathBuf, process::Command};

#[derive(Clone, Copy)]
enum Backend {
    Msvc,
    Llvm,
}

/// (name, backend, scalarize (patched slang-llvm, SLANG_LLVM_SCALARIZE=1), extra slangc args)
/// msvc_fast / msvc_avx512 were dropped after S4: identical to msvc / msvc_avx2.
const CONFIGS: [(&str, Backend, bool, &[&str]); 7] = [
    ("msvc", Backend::Msvc, false, &[]),
    ("msvc_avx2", Backend::Msvc, false, &["-fp-mode", "fast", "-Xvisualstudio", "/arch:AVX2"]),
    ("llvm", Backend::Llvm, false, &[]),
    ("llvm_avx2", Backend::Llvm, false, &["-llvm-features", "+avx2,+fma"]),
    ("llvm_sc", Backend::Llvm, true, &[]),
    ("llvm_sc_avx2", Backend::Llvm, true, &["-llvm-features", "+avx2,+fma"]),
    ("llvm_sc_avx512", Backend::Llvm, true, &["-llvm-features", "+avx512f,+avx512vl,+avx2,+fma"]),
];

fn repo_root() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("..").join("..")
}

fn slangc() -> PathBuf {
    if let Ok(p) = env::var("SLANGC") {
        return p.into();
    }
    let own = repo_root().join("third_party/slang-src-2026.8/bin/slangc.exe");
    if own.exists() {
        return own;
    }
    if let Ok(sdk) = env::var("VULKAN_SDK") {
        let p = PathBuf::from(sdk).join("Bin").join("slangc.exe");
        if p.exists() {
            return p;
        }
    }
    "slangc".into()
}

fn run(cmd: &mut Command, what: &str) {
    let o = cmd.output().unwrap_or_else(|e| panic!("{what}: failed to start: {e}"));
    for line in String::from_utf8_lossy(&o.stderr).lines().filter(|l| !l.contains("C5051")) {
        println!("cargo:warning={what}: {line}");
    }
    assert!(o.status.success(), "{what} failed:\n{}", String::from_utf8_lossy(&o.stdout));
}

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let slangc = slangc();
    let linker = repo_root().join("tools/link-kernel-dll.ps1");
    for (name, backend, scalarize, extra) in CONFIGS {
        let dll = out.join(format!("s4_{name}.dll"));
        match backend {
            Backend::Msvc => {
                run(
                    Command::new(&slangc).args(["kernels/s4.slang", "-target", "shader-sharedlib", "-O3"]).args(extra).arg("-o").arg(&dll),
                    &format!("slangc[{name}]"),
                );
            }
            Backend::Llvm => {
                let obj = out.join(format!("s4_{name}.obj"));
                run(
                    Command::new(&slangc)
                        .env("SLANG_LLVM_SCALARIZE", if scalarize { "1" } else { "0" })
                        // CPU-via-LLVM defaults StructuredBuffer to std430 (float3 = 16 B stride);
                        // -fvk-use-c-layout gives the same C layout as the C++ path (12 B).
                        .args(["kernels/s4.slang", "-target", "object-code", "-O3", "-emit-cpu-via-llvm", "-fvk-use-c-layout"])
                        .args(extra)
                        .arg("-o")
                        .arg(&obj),
                    &format!("slangc[{name}]"),
                );
                run(
                    Command::new("powershell")
                        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                        .arg(&linker)
                        .arg("-Obj")
                        .arg(&obj)
                        .arg("-Out")
                        .arg(&dll),
                    &format!("link[{name}]"),
                );
            }
        }
    }
    let cpp = out.join("s4_generated.cpp");
    run(Command::new(&slangc).args(["kernels/s4.slang", "-target", "cpp", "-O3", "-o"]).arg(&cpp), "slangc[cpp]");
    println!("cargo:rerun-if-changed=kernels/s4.slang");
    println!("cargo:rerun-if-env-changed=SLANGC");
    println!("cargo:rustc-env=S4_OUT={}", out.display());
    println!("cargo:rustc-env=S4_SLANGC={}", slangc.display());
}
