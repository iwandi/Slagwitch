//! Kernels (spec 15 §2, C0): uniforms, inputs, outputs that grow in chunks, scratch memory, error
//! codes, element sizes checked against the Rust types, starting over and resuming when a call's
//! magazine runs out, random access across chunks, the build cache.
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

#[test]
fn outputs_span_chunks_and_kernels_resume() {
    let mut lib = lib("chunks");
    // 5M u32 = 306 chunks: more than a first magazine (64): the kernel without State starts over
    let n = 5_000_000u32;
    let out = lib.call("fill").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert!(out.stats.restarts >= 1, "{:?}", out.stats);
    let v: Vec<u32> = out.get("v").unwrap();
    assert_eq!(v.len(), n as usize);
    assert!(v.iter().enumerate().all(|(i, &x)| x == 3 * i as u32));
    assert_eq!(out.chunks("v").unwrap().len(), 306);
    // a second call of the same size takes no chunks and runs once
    let out = lib.call("fill").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert_eq!((out.stats.runs, out.stats.chunks_taken), (1, 0), "{:?}", out.stats);

    // the resumable kernel continues where it stopped: no element twice, each run resumed at its i
    let n = 9_000_000u32;
    let out = lib.call("fill_resume").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert!(out.stats.resumes >= 1 && out.stats.restarts == 0, "{:?}", out.stats);
    let v: Vec<u32> = out.get("v").unwrap();
    assert_eq!(v.len(), n as usize);
    assert!(v.iter().enumerate().all(|(i, &x)| x == 3 * i as u32));
    let entries: Vec<u32> = out.get("entries").unwrap();
    assert_eq!(entries.len() as u32, out.stats.runs);
    assert!(entries.windows(2).all(|w| w[0] < w[1]) && entries[0] == 0, "{entries:?}");

    // random access across chunks, structs with a u64 in C layout
    let n = 300_000u32;
    let out = lib.call("scatter").unwrap().uniform("n", &n).unwrap().run().unwrap();
    let items: Vec<Item> = out.get("items").unwrap();
    assert_eq!(items.len(), n as usize);
    for (i, it) in items.iter().enumerate().step_by(997) {
        assert_eq!(*it, Item { a: i as u32, h: ((i as u64) << 32) | 0x5555, p: [i as f32, -1.0, 2.0] });
    }

    // trimming returns the chunks; the next call takes them again
    lib.trim();
    let out = lib.call("fill").unwrap().uniform("n", &1000u32).unwrap().run().unwrap();
    assert_eq!(out.stats.chunks_taken, 1);
}

#[test]
fn flat_arrays_grow_between_runs() {
    let mut lib = lib("flat");
    // a refused resize: the kernel without State starts over once with room
    let n = 200_000u32;
    let out = lib.call("flat_scatter").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert_eq!(out.stats.restarts, 1, "{:?}", out.stats);
    let v: Vec<u32> = out.get("v").unwrap();
    assert_eq!(v.len(), n as usize);
    assert!(v.iter().enumerate().all(|(i, &x)| x == 5 * i as u32));
    assert_eq!(out.chunks("v").unwrap().len(), 1, "a flat output is one piece");
    let items: Vec<Item> = out.get("items").unwrap();
    for (i, it) in items.iter().enumerate().step_by(991) {
        assert_eq!(*it, Item { a: i as u32, h: ((i as u64) << 32) | 0x7777, p: [i as f32, 3.0, -2.0] });
    }
    // the same size again: it fits the first time
    let out = lib.call("flat_scatter").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert_eq!(out.stats.runs, 1, "{:?}", out.stats);

    // a resumable kernel: each refusal resumes with a larger run that keeps what it holds
    let n = 3_000_000u32;
    let out = lib.call("flat_resume").unwrap().uniform("n", &n).unwrap().run().unwrap();
    assert!(out.stats.resumes >= 3 && out.stats.restarts == 0, "{:?}", out.stats);
    let v: Vec<u32> = out.get("v").unwrap();
    assert_eq!(v.len(), n as usize);
    assert!(v.iter().enumerate().all(|(i, &x)| x == i as u32 ^ 0xABCD));
    // capacity up front: no resume
    let out = lib.call("flat_resume").unwrap().uniform("n", &10_000_000u32).unwrap().capacity("v", 10_000_000).unwrap().run().unwrap();
    assert_eq!(out.stats.runs, 1, "{:?}", out.stats);
    lib.trim();
}
