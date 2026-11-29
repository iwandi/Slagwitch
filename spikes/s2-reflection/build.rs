//! Compiles every job once per access strategy:
//!   jobs_<Strategy>.dll  + jobs_<Strategy>.json (reflection)
//! The same entry point can't be specialized twice in one slangc call, and the exported
//! symbol names would collide anyway. So there is one DLL per strategy, holding all jobs.
use std::{env, path::PathBuf, process::Command};

const STRATEGIES: [&str; 3] = ["Direct", "Masked", "Indexed"];
const JOBS: [&str; 2] = ["integrate", "drag"];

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

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    for s in STRATEGIES {
        let dll = out.join(format!("jobs_{s}.dll"));
        let json = out.join(format!("jobs_{s}.json"));
        let mut cmd = Command::new(slangc());
        cmd.args(["kernels/jobs.slang", "-I", "kernels", "-target", "shader-sharedlib", "-O3"]);
        for j in JOBS {
            cmd.args(["-entry", j, "-specialize", s]);
        }
        cmd.arg("-o").arg(&dll).arg("-reflection-json").arg(&json);
        let o = cmd.output().expect("failed to start slangc (set SLANGC or VULKAN_SDK)");
        for line in String::from_utf8_lossy(&o.stderr).lines().filter(|l| !l.contains("C5051")) {
            println!("cargo:warning=slangc[{s}]: {line}");
        }
        assert!(o.status.success(), "slangc failed for strategy {s}");
    }
    for f in ["kernels/jobs.slang", "kernels/fabric.slang", "kernels/schema.slang"] {
        println!("cargo:rerun-if-changed={f}");
    }
    println!("cargo:rustc-env=S2_OUT={}", out.display());
}
