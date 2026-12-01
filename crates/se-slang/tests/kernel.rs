//! Kernels (spec 15 §2, C0): uniforms, inputs, outputs that grow over reruns, scratch memory,
//! error codes, element sizes checked against the Rust types, the build cache.
use se_slang::kernel::{KernelOptions, build_kernels};
use std::path::Path;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Item {
    a: u32,
    h: u64,
    p: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    n: u32,
    scale: f32,
}

fn lib(out: &str) -> se_slang::kernel::KernelLib {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/kernel");
    let project = se_schema::load_project(&dir).map_err(|e| se_schema::report(&e)).unwrap();
    let compiled = se_schema::compile(&project).map_err(|e| se_schema::report(&e)).unwrap();
    let f = se_fabric::Fabric::create(compiled.arena, &compiled.schema).unwrap();
    let opts = KernelOptions {
        out_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-kernels").join(out),
        files: project.kernel_files(),
        cpu_features: se_slang::host_cpu_features(),
    };
    build_kernels(&f.schema(), &opts).unwrap()
}

#[test]
fn kernels_grow_their_outputs() {
    let mut lib = lib("grow");
    assert!(lib.has("squares") && lib.has("count_up"));
    let xs = [1.0f32, 2.0, 3.0];
    let out = lib.call("squares").unwrap().uniform("p", &Params { n: 1000, scale: 0.5 }).unwrap().input("xs", &xs).unwrap().run().unwrap();
    let ys: Vec<f32> = out.get("ys").unwrap();
    assert_eq!(ys.len(), 1000);
    for (i, y) in ys.iter().enumerate() {
        assert_eq!(*y, xs[i % 3] * 0.5 + (i * i) as f32);
    }
    let items: Vec<Item> = out.get("items").unwrap();
    assert_eq!(items.len(), 1000);
    assert_eq!(items[999], Item { a: 999, h: 999u64 << 40, p: [999.0, 0.0, 1.0] });
    assert_eq!(out.len("tmp").unwrap(), 3000);
    // wrong Rust types are refused
    assert!(out.get::<u64>("ys").is_err());

    // an empty input reads zeros; a smaller call reuses the buffers
    let out =
        lib.call("squares").unwrap().uniform("p", &Params { n: 4, scale: 1.0 }).unwrap().input::<f32>("xs", &[]).unwrap().run().unwrap();
    assert_eq!(out.get::<f32>("ys").unwrap(), vec![0.0, 1.0, 4.0, 9.0]);

    // error codes
    let e =
        lib.call("squares").unwrap().uniform("p", &Params { n: 13, scale: 1.0 }).unwrap().input("xs", &xs).unwrap().run().err().unwrap();
    assert!(e.contains("error 7"), "{e}");
    // missing inputs and wrong sizes
    assert!(lib.call("squares").unwrap().uniform("p", &Params { n: 1, scale: 1.0 }).unwrap().run().is_err());
    assert!(lib.call("squares").unwrap().uniform("p", &0u8).is_err());
    assert!(lib.call("nope").is_err());

    // void kernels
    let out = lib.call("count_up").unwrap().uniform("n", &100u32).unwrap().capacity("v", 8).unwrap().run().unwrap();
    assert_eq!(out.get::<u32>("v").unwrap(), (1..=100).rev().collect::<Vec<u32>>());
}

#[test]
fn kernel_builds_are_cached() {
    drop(lib("cache"));
    let key = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-kernels/cache/kernels.key");
    let t = std::fs::metadata(&key).unwrap().modified().unwrap();
    let mut l = lib("cache");
    assert_eq!(std::fs::metadata(&key).unwrap().modified().unwrap(), t, "unchanged sources do not recompile");
    assert!(l.call("count_up").unwrap().uniform("n", &3u32).unwrap().run().is_ok());
}
