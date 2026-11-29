//! M6a: spatial domain index + `Region_<domain>` neighbor queries from Slang (boids), bit-exact
//! against a Rust reference that walks the same grid in the same order.
mod common;
use common::{F3, out_dir};
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{IndexMode, cell_coord, cell_index};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const R: f32 = 5.0;
const DT: f32 = 0.25;
const LO: f32 = -32.0;
const CELL: f32 = 8.0;
const CELLS: u32 = 8;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/boids")
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn module(test: &str) -> JobModule {
    let f = fabric();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join("jobs/boids.slang")], cpu_features: host_cpu_features() };
    build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"))
}

fn runtime(m: &JobModule, threads: usize) -> Runtime {
    let mut ex = Executor::load(m.clone()).unwrap();
    let j = ex.job_id("flock").unwrap();
    ex.set_uniform(j, "radius", R).unwrap();
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap()
}

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn hash(x: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h % 10_000) as f32 / 10_000.0
}

/// Boids in a 60^3 box (a few start outside the domain bounds), rocks, holes.
fn world(f: &mut Fabric) -> Vec<u32> {
    let mut boids = spawn(f, "boid", 4_000);
    let rocks = spawn(f, "rock", 500);
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    for &id in &boids {
        let p = [hash(id * 3) * 60.0 - 30.0, hash(id * 3 + 1) * 60.0 - 30.0, hash(id * 3 + 2) * 70.0 - 35.0];
        f.write(id, pos, p);
        f.write(id, vel, [hash(id + 7) - 0.5, hash(id + 11) - 0.5, hash(id + 13) - 0.5]);
    }
    for &id in &rocks {
        f.write(id, pos, [0.0f32, 0.0, 0.0]); // right in the middle, never a neighbor
    }
    for &id in boids.iter().filter(|id| *id % 17 == 0) {
        f.despawn(f.handle(id)).unwrap();
    }
    boids.retain(|id| id % 17 != 0);
    boids
}

fn coord(v: f32) -> u32 {
    cell_coord(v, LO, 1.0 / CELL, CELLS)
}

/// Reference frame: snapshot, grid, flock (cells z, y, x; ids ascending), then move.
fn ref_frame(f: &mut Fabric, boids: &[u32]) {
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    let snap: BTreeMap<u32, (F3, F3)> = boids.iter().map(|&id| (id, (f.read(id, pos).unwrap(), f.read(id, vel).unwrap()))).collect();
    let mut grid: BTreeMap<[u32; 3], Vec<u32>> = BTreeMap::new();
    for (&id, (p, _)) in &snap {
        grid.entry([coord(p[0]), coord(p[1]), coord(p[2])]).or_default().push(id);
    }
    for &id in boids {
        let (p, mut v) = snap[&id];
        let (lo, hi) = ([0, 1, 2].map(|a| coord(p[a] - R)), [0, 1, 2].map(|a| coord(p[a] + R)));
        let (mut sep, mut ali, mut coh, mut n) = ([0.0f32; 3], [0.0f32; 3], [0.0f32; 3], 0u32);
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    for &o in grid.get(&[x, y, z]).map(Vec::as_slice).unwrap_or(&[]) {
                        let (q, w) = snap[&o];
                        let d = [q[0] - p[0], q[1] - p[1], q[2] - p[2]];
                        if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > R * R || o == id {
                            continue;
                        }
                        for a in 0..3 {
                            sep[a] += p[a] - q[a];
                            ali[a] += w[a];
                            coh[a] += q[a];
                        }
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            let inv = 1.0 / n as f32;
            v = [0, 1, 2].map(|a| v[a] + sep[a] * 0.05 + (ali[a] * inv - v[a]) * 0.1 + (coh[a] * inv - p[a]) * 0.01);
        }
        f.write(id, vel, v);
    }
    for &id in boids {
        let (p, v): (F3, F3) = (f.read(id, pos).unwrap(), f.read(id, vel).unwrap());
        f.write(id, pos, [p[0] + v[0] * DT, p[1] + v[1] * DT, p[2] + v[2] * DT]);
    }
}

#[test]
fn boids_match_the_reference_bit_exactly() {
    let m = module("boids_ref");
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 6;
    let mut reff = fabric();
    let boids = world(&mut reff);
    for _ in 0..frames {
        ref_frame(&mut reff, &boids);
    }
    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads);
        assert_eq!(world(rt.fabric_mut()), boids);
        for _ in 0..frames {
            let s = rt.run_frame(DT).unwrap();
            assert_eq!(s.spatial, boids.len() as u32, "only live boids are indexed (not rocks, not holes)");
        }
        let f = rt.fabric();
        for name in ["Transform.pos", "Velocity.linear"] {
            let fr = f.field(name).unwrap();
            for &id in &boids {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
    }
}

#[test]
fn neighbors_are_found_and_cells_are_row_major() {
    // every boid has neighbors in this density; the reference count must be well above zero
    let mut f = fabric();
    let boids = world(&mut f);
    let pos = f.field("Transform.pos").unwrap();
    let ps: Vec<F3> = boids.iter().map(|&id| f.read(id, pos).unwrap()).collect();
    let mut pairs = 0u64;
    for (i, p) in ps.iter().enumerate().take(200) {
        pairs +=
            ps.iter().enumerate().filter(|(j, q)| *j != i && (0..3).map(|a| (q[a] - p[a]) * (q[a] - p[a])).sum::<f32>() <= R * R).count()
                as u64;
    }
    assert!(pairs > 200, "average neighbors per boid: {}", pairs as f64 / 200.0);
    // cells are keyed row-major (x fastest), so a row of cells is one contiguous entry range
    assert_eq!(cell_index(&[8, 8, 8], [1, 0, 0]), 1);
    assert_eq!(cell_index(&[8, 8, 8], [0, 1, 0]), 8);
    assert_eq!(cell_index(&[8, 8, 8], [7, 7, 7]), 511);
    assert_eq!(cell_index(&[1024, 1024, 1], [3, 2, 0]), 2051);
    assert_eq!((coord(-100.0), coord(-32.0), coord(-24.001), coord(31.9), coord(500.0)), (0, 0, 0, 7, 7));
}

fn module_file(test: &str, file: &str) -> JobModule {
    let f = fabric();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join(file)], cpu_features: host_cpu_features() };
    build_jobs(&f.schema(), &opts).unwrap_or_else(|e| {
        panic!(
            "build_jobs:
{e}"
        )
    })
}

#[test]
fn range_iteration_matches_entry_iteration() {
    // next_range (rows of cells, caller tests entries) and next (matching entries) visit the same
    // entries in the same order: identical results
    let (a, b) = (module("boids_next"), module_file("boids_range", "jobs/boids_cells.slang"));
    let mut ra = runtime(&a, 4);
    let mut rb = runtime(&b, 4);
    let boids = world(ra.fabric_mut());
    world(rb.fabric_mut());
    for _ in 0..4 {
        ra.run_frame(DT).unwrap();
        rb.run_frame(DT).unwrap();
    }
    for name in ["Transform.pos", "Velocity.linear"] {
        let (fa, fb) = (ra.fabric().field(name).unwrap(), rb.fabric().field(name).unwrap());
        for &id in &boids {
            assert_eq!(ra.fabric().get(id, fa), rb.fabric().get(id, fb), "{name} id {id}");
        }
    }
}

#[test]
fn box_queries_over_a_fine_2d_grid() {
    let m = module_file("boids_box", "jobs/markers.slang");
    let mut ex = Executor::load(m).unwrap();
    let j = ex.job_id("count").unwrap();
    let half = 6.5f32;
    ex.set_uniform(j, "half", half).unwrap();
    let mut f = fabric();
    let ui = f.schema().find_domain("ui").unwrap();
    assert_eq!(se_slang::dense_cells(&f.schema().domain(ui)), 0, "1M cells: binary-search rows");
    let ids = spawn(&mut f, "marker", 3_000);
    let (origin, hits) = (f.field("Ui.origin").unwrap(), f.field("Hits.n").unwrap());
    let pts: Vec<[f32; 2]> = ids.iter().map(|&id| [hash(id * 5) * 200.0 + 400.0, hash(id * 5 + 1) * 200.0 + 400.0]).collect();
    for (&id, p) in ids.iter().zip(&pts) {
        f.write(id, origin, *p);
    }
    ex.run(j, &mut f);
    let mut total = 0;
    for (i, &id) in ids.iter().enumerate() {
        let p = pts[i];
        let want = pts.iter().filter(|q| (0..2).all(|a| q[a] >= p[a] - half && q[a] <= p[a] + half)).count() as u32;
        assert_eq!(f.read::<u32>(id, hits), Some(want), "marker {id}");
        total += want;
    }
    assert!(total > 3 * ids.len() as u32, "boxes hold several markers: {total}");
    assert_eq!(ex.index_stats(ui).unwrap().entries, 3_000, "only markers are in the ui domain");
}

fn runtime_of(m: &JobModule, threads: usize) -> Runtime {
    let mut ex = Executor::load(m.clone()).unwrap();
    if let Ok(j) = ex.job_id("flock") {
        ex.set_uniform(j, "radius", R).unwrap();
    }
    if let Ok(j) = ex.job_id("count") {
        ex.set_uniform(j, "half", 6.5f32).unwrap();
    }
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap()
}

fn markers(f: &mut Fabric) -> (Vec<u32>, Vec<[f32; 2]>) {
    let ids = spawn(f, "marker", 3_000);
    let origin = f.field("Ui.origin").unwrap();
    let pts: Vec<[f32; 2]> = ids.iter().map(|&id| [hash(id * 5) * 300.0 + 350.0, hash(id * 5 + 1) * 300.0 + 350.0]).collect();
    for (&id, p) in ids.iter().zip(&pts) {
        f.write(id, origin, *p);
    }
    (ids, pts)
}

#[test]
fn k_nearest_matches_brute_force() {
    let m = module_file("boids_knn", "jobs/markers.slang");
    let mut ex = Executor::load(m).unwrap();
    let j = ex.job_id("nearest3").unwrap();
    let mut f = fabric();
    let (ids, pts) = markers(&mut f);
    ex.run(j, &mut f);
    let near = f.field("Near.n").unwrap();
    let (a, b, c) = (f.field("Near.a").unwrap(), f.field("Near.b").unwrap(), f.field("Near.c").unwrap());
    let mut full = 0;
    for (i, &id) in ids.iter().enumerate() {
        let p = pts[i];
        let mut cand: Vec<(f32, u32)> = ids
            .iter()
            .zip(&pts)
            .filter(|&(&o, _)| o != id)
            .map(|(&o, q)| ((q[0] - p[0]) * (q[0] - p[0]) + (q[1] - p[1]) * (q[1] - p[1]), o))
            .filter(|&(d, _)| d <= 40.0 * 40.0)
            .collect();
        cand.sort_by(|x, y| x.0.total_cmp(&y.0));
        let want: Vec<u32> = cand.iter().take(3).map(|x| x.1).collect();
        let n: u32 = f.read(id, near).unwrap();
        let got: Vec<u32> = [a, b, c].iter().take(n as usize).map(|&fr| f.read::<u32>(id, fr).unwrap()).collect();
        assert_eq!(got, want, "marker {id}");
        full += (n == 3) as u32;
    }
    assert!(full > 2_000, "most markers have three neighbors: {full}");
}

#[test]
fn indexes_are_updated_in_place_or_reused_when_possible() {
    // flock only writes Velocity (a group field): after the first frame the index is updated in
    // place; touching the fabric through fabric_mut forces full rebuilds, with the same results
    let m = module_file("boids_incr", "jobs/flock_only.slang");
    let (mut a, mut b) = (runtime_of(&m, 4), runtime_of(&m, 4));
    let boids = world(a.fabric_mut());
    world(b.fabric_mut());
    let world_d = a.fabric().schema().find_domain("world").unwrap();
    let mut modes = Vec::new();
    for _ in 0..5 {
        a.run_frame(DT).unwrap();
        modes.push(a.executor().index_stats(world_d).unwrap().mode);
        let _ = b.fabric_mut(); // forces a full rebuild every frame
        b.run_frame(DT).unwrap();
        assert_eq!(b.executor().index_stats(world_d).unwrap().mode, IndexMode::Full);
    }
    assert_eq!(modes, [IndexMode::Full, IndexMode::Updated, IndexMode::Updated, IndexMode::Updated, IndexMode::Updated]);
    let vel = a.fabric().field("Velocity.linear").unwrap();
    for &id in &boids {
        assert_eq!(a.fabric().get(id, vel), b.fabric().get(id, vel), "id {id}");
    }

    // count reads the ui index and writes Hits only: the index is reused
    let m = module_file("boids_reuse", "jobs/markers.slang");
    let mut rt = runtime_of(&m, 2);
    let (ids, _) = markers(rt.fabric_mut());
    let ui = rt.fabric().schema().find_domain("ui").unwrap();
    rt.run_frame(DT).unwrap();
    rt.run_frame(DT).unwrap();
    assert_eq!(rt.executor().index_stats(ui).unwrap().mode, IndexMode::Reused);
    // a host write is seen: forced full rebuild, the moved marker counts its new neighbors
    let (origin, hits) = (rt.fabric().field("Ui.origin").unwrap(), rt.fabric().field("Hits.n").unwrap());
    let target: [f32; 2] = rt.fabric().read(ids[1], origin).unwrap();
    rt.fabric_mut().write(ids[0], origin, target);
    rt.run_frame(DT).unwrap();
    assert_eq!(rt.executor().index_stats(ui).unwrap().mode, IndexMode::Full);
    let (h0, h1): (u32, u32) = (rt.fabric().read(ids[0], hits).unwrap(), rt.fabric().read(ids[1], hits).unwrap());
    assert_eq!(h0, h1, "both markers now see the same box");
}
