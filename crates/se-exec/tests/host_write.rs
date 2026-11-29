//! G0 (spec 10 §6.1): `Runtime::write` changes fields between frames like a job would. Neighbor
//! queries and detectors see the new values, and the spatial index updates in place (M6c: as long
//! as no instance changes cell), where a write through `fabric_mut` rebuilds it from scratch.
mod common;
use common::{F3, out_dir};
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{Executor, IndexMode};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::Path;

const N: u32 = 4_096;

fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFFFF) as f32 / 16_777_216.0
}

/// A spot within 2 of the centre of a random cell (cells are 8 wide): `jitter` moves stay inside.
fn cell_of(i: u32) -> F3 {
    let c = |h: f32| (h * 12.0).floor() * 8.0 - 48.0 + 4.0;
    [c(hash(i * 3)), c(hash(i * 3 + 1)), c(hash(i * 3 + 2))]
}

fn spot(i: u32, jitter: u32) -> F3 {
    let c = cell_of(i);
    let j = |k: u32| (hash(jitter * 7 + k) - 0.5) * 4.0;
    [c[0] + j(0), c[1] + j(1), c[2] + j(2)]
}

/// Each test builds into its own directory: parallel tests must not link the same objects.
fn runtime(test: &str) -> (Runtime, Vec<u32>) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/hostwrite");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data.join("jobs/query.slang")], cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let ids = common::spawn(&mut f, "dot", N);
    let pos = f.field("Transform.pos").unwrap();
    for &id in &ids {
        f.write(id, pos, spot(id, 0));
    }
    let solve = SolveOptions { phases: vec!["query".into()], ..Default::default() };
    let rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 4, reserve: 0, pin: false }).unwrap();
    (rt, ids)
}

/// Brute-force neighbor counts (radius 4, as `near`).
fn reference(f: &Fabric, ids: &[u32]) -> Vec<u32> {
    let pos = f.field("Transform.pos").unwrap();
    let p: Vec<F3> = ids.iter().map(|&id| f.read(id, pos).unwrap()).collect();
    let d = |a: F3, b: F3| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    (0..ids.len()).map(|i| (0..ids.len()).filter(|&j| j != i && d(p[i], p[j]) <= 4.0).count() as u32).collect()
}

#[test]
fn host_writes_update_queries_and_detectors_incrementally() {
    let (mut rt, ids) = runtime("host_write_incremental");
    let (pos, near, seen) =
        (rt.fabric().field("Transform.pos").unwrap(), rt.fabric().field("Near.n").unwrap(), rt.fabric().field("Seen.n").unwrap());
    let world = rt.fabric().schema().find_domain("world").unwrap();
    let mode = |rt: &Runtime| rt.executor().index_stats(world).unwrap().mode;
    rt.run_frame(0.01).unwrap();
    assert_eq!(mode(&rt), IndexMode::Full, "the first frame builds the index");
    let seen_before: u32 = ids.iter().map(|&id| rt.fabric().read::<u32>(id, seen).unwrap()).sum();

    // 1,000 frames, each moving one dot within its cell through the host-write path
    let mut moved = 0u32;
    for k in 0..1_000u32 {
        let id = ids[((k * 997) % N) as usize];
        assert!(rt.write(id, pos, spot(id, k + 1)));
        rt.run_frame(0.01).unwrap();
        assert_eq!(mode(&rt), IndexMode::Updated, "frame {k}: the index is updated in place");
        assert_eq!(rt.executor().index_stats(world).unwrap().pages, 1, "frame {k}: one changed page");
        moved += 1;
    }
    let near_now: Vec<u32> = ids.iter().map(|&id| rt.fabric().read(id, near).unwrap()).collect();
    assert_eq!(near_now, reference(rt.fabric(), &ids), "queries see the host-written positions");
    // the detector visited every written page once per write (its page's other dots too)
    let seen_after: u32 = ids.iter().map(|&id| rt.fabric().read::<u32>(id, seen).unwrap()).sum();
    assert!(seen_after - seen_before >= moved, "the detector saw every host write");

    // crossing a cell rebuilds the index (the M6c rule, not the write path); so does any write
    // through fabric_mut, even within the cell
    assert!(rt.write(ids[1], pos, cell_of(N + 1)));
    rt.run_frame(0.01).unwrap();
    assert_eq!(mode(&rt), IndexMode::Full, "an instance changed cell");
    rt.fabric_mut().write(ids[2], pos, spot(ids[2], 5_000));
    rt.run_frame(0.01).unwrap();
    assert_eq!(mode(&rt), IndexMode::Full, "fabric_mut forces a full rebuild");
    let near_now: Vec<u32> = ids.iter().map(|&id| rt.fabric().read(id, near).unwrap()).collect();
    assert_eq!(near_now, reference(rt.fabric(), &ids));
}

#[test]
fn writes_to_missing_fields_are_rejected() {
    let (mut rt, ids) = runtime("host_write_missing");
    let pos = rt.fabric().field("Transform.pos").unwrap();
    let h = rt.fabric().handle(ids[0]);
    assert!(rt.fabric_mut().despawn(h).unwrap());
    assert!(!rt.write(ids[0], pos, [0.0f32; 3]), "a despawned instance has no fields");
    assert!(rt.write(ids[1], pos, [1.0f32, 2.0, 3.0]));
    assert_eq!(rt.fabric().read::<F3>(ids[1], pos), Some([1.0, 2.0, 3.0]));
}
